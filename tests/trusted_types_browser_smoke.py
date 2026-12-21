#!/usr/bin/env python3
"""Real-browser smoke for issue #16 W4-06 (Trusted Types).

jsdom implements no Trusted Types, so only a real Chromium can prove the
assembled pages still render with `require-trusted-types-for 'script'`. This
script serves the assembled pages from a local static server (with the page's
meta CSP also sent as a response header), answers every /api and /auth call
with fixed JSON, and drives the main surfaces:

  login/terminal → settings (every tab) → files (files / empty dir / Markdown)
  → new-session, rename-session and rename-group dialogs → devices →
  trusted-devices page → admin page → debug console `js 1+1` → agent sandbox
  frame + worker run

Passes when: zero securitypolicyviolation events, zero Trusted Types
TypeErrors in any frame's console, and the expected DOM for each step exists.
A browser without window.trustedTypes SKIPs (old engine / jsdom).

Never touches a real environment. Run:

  python3 tests/trusted_types_browser_smoke.py
  OMT_WEB_STATIC_DIR=/path/to/oh-my-term/web/static \
    OMT_TT_EVIDENCE_DIR=/path/to/evidence python3 tests/trusted_types_browser_smoke.py
"""

import json
import os
import re
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlparse

os.environ.setdefault("NO_PROXY", "localhost,127.0.0.1")
os.environ.setdefault("no_proxy", "localhost,127.0.0.1")

try:
    from playwright.sync_api import sync_playwright
except ImportError:
    print("SKIP: playwright not installed (pip install playwright + playwright install chromium)")
    sys.exit(0)

TESTS_ROOT = Path(__file__).resolve().parents[1]


def evidence_dir() -> Path:
    env = os.environ.get("OMT_TT_EVIDENCE_DIR")
    path = Path(env) if env else (TESTS_ROOT / "evidence" / "trusted-types-smoke")
    path.mkdir(parents=True, exist_ok=True)
    return path


def find_static() -> Path:
    explicit = os.environ.get("OMT_WEB_STATIC_DIR")
    if explicit:
        path = Path(explicit)
        if not (path / "terminal.html").is_file():
            raise FileNotFoundError(f"OMT_WEB_STATIC_DIR has no terminal.html: {path}")
        return path
    candidates = [
        TESTS_ROOT / "web" / "static",
        TESTS_ROOT.parent / "oh-my-term" / "web" / "static",
        Path.cwd() / "web" / "static",
        Path.cwd() / "oh-my-term" / "web" / "static",
    ]
    for candidate in candidates:
        if (candidate / "terminal.html").is_file():
            return candidate
    print("SKIP: assembled web/static not found (run `make assemble`, "
          "or set OMT_WEB_STATIC_DIR)", file=sys.stderr)
    sys.exit(0)


STATIC = find_static()
EVIDENCE = evidence_dir()
CSP_META_RE = re.compile(
    r'<meta http-equiv="Content-Security-Policy" content="(omt-csp-v1; [^"]*)"')


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def _send(self, body: bytes, content_type: str, csp: str = ""):
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Frame-Options", "DENY")
        if csp:
            self.send_header("Content-Security-Policy", csp)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        path = urlparse(self.path).path
        rel = path.lstrip("/") or "terminal.html"
        target = (STATIC / rel).resolve()
        if STATIC not in target.parents and target != STATIC:
            self.send_error(404)
            return
        if not target.is_file():
            self.send_error(404)
            return
        body = target.read_bytes()
        csp = ""
        if target.suffix == ".html":
            match = CSP_META_RE.search(body.decode("utf-8", "replace"))
            if match:
                csp = match.group(1)
                # Simulate the current nginx $csp_ui: it has not synced the
                # Trusted Types directives yet (main-session todo). The meta
                # policy carries them, so enforcement must work even when the
                # response header only contributes the other directives.
                csp = re.sub(r"require-trusted-types-for 'script';\s*", "", csp)
                csp = re.sub(r"trusted-types [^;\"]+;?\s*", "", csp)
        types = {
            ".html": "text/html; charset=utf-8",
            ".json": "application/json; charset=utf-8",
            ".png": "image/png",
        }
        self._send(body, types.get(target.suffix, "application/octet-stream"), csp)


def server_url() -> str:
    httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{httpd.server_address[1]}"


DEVICE = {
    "id": "dev-smoke-1",
    "name": "Smoke Device <img src=x onerror=alert(1)>",
    "status": "active",
    "connected": True,
    "online": True,
    "client_os": "linux",
    "last_seen": "2026-11-26T00:00:00Z",
    "created_at": "2026-11-01T00:00:00Z",
}
SESSION = {
    "id": "sid-smoke-1",
    "name": "smoke-session",
    "group_name": "smoke-group",
    "device_id": DEVICE["id"],
    "status": "active",
    "connected": True,
    "created_at": "2026-11-26T00:00:00Z",
}


def api_payload(path: str, method: str):
    """Fixed answers for everything the pages fetch. Shapes mirror omts."""
    if path.endswith("/auth/status"):
        return {"user_id": 1, "username": "smoke", "role": "admin"}
    if path.endswith("/api/v1/version"):
        return {"project_version": "9.9.9-smoke"}
    if path.endswith("/api/v1/user/profile"):
        return {"username": "smoke", "display_name": "Smoke User", "email": "smoke@example.invalid",
                "role": "admin", "status": "active", "totp_enabled": False,
                "created_at": "2026-01-01T00:00:00Z"}
    if path.endswith("/api/v1/user/oauth-links"):
        return []
    if path.endswith("/api/v1/user/trusted-devices"):
        return []
    if path.endswith("/api/v1/user/prefs"):
        return {"prefs": {}}
    if path.endswith("/api/v1/user/recovery-hint"):
        return {}
    if path.endswith("/api/v1/devices"):
        return {"devices": [DEVICE]}
    if path.endswith("/api/v1/terminal/sessions"):
        return [SESSION]
    if path.endswith("/api/v1/terminal/clients"):
        return [DEVICE]
    if path.endswith("/api/v1/admin/users"):
        return []
    if path.endswith("/api/v1/admin/oauth-providers"):
        return []
    if path.endswith("/api/v1/admin/settings"):
        return {"file_transfer_relay_bps": 0, "mirror_origins": [], "mirror_locked": False}
    if path.endswith("/api/v1/admin/audit-log"):
        return []
    if "/api/v1/admin/" in path:
        return {}
    if "/api/v1/terminal/sessions/" in path:
        return {}
    return {}


INIT_SCRIPT = r"""
(() => {
    try {
        if (window === window.top) {
            const identity = {
                public_key: 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAISmokeTestIdentity smoke',
                private_key_jwk: { kty: 'OKP', crv: 'Ed25519', x: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA', d: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA' },
                encrypted: false,
                client_name: 'smoke'
            };
            localStorage.setItem('omt_identity', JSON.stringify(identity));
            localStorage.setItem('omt_client_name', 'smoke');
            localStorage.setItem('omt_onboarding_confirmed', '1');
            localStorage.setItem('omt_known_hosts', JSON.stringify({
                'dev-smoke-1': {
                    device_name: 'Smoke <img src=x onerror=alert(2)>',
                    hostname: 'smoke-host',
                    fingerprint: 'SHA256:smoke',
                    verification: 'bootstrap',
                    first_seen: '2026-11-01T00:00:00Z',
                    last_seen: '2026-11-26T00:00:00Z'
                }
            }));
        }
    } catch (_) { /* opaque frame: no storage access */ }
    window.__ttViolations = [];
    document.addEventListener('securitypolicyviolation', (e) => {
        const entry = {
            directive: e.effectiveDirective,
            blocked: e.blockedURI,
            sample: e.sample,
            policy: e.disposition,
        };
        try { window.__ttViolations.push(entry); } catch (_) {}
        // Console events are visible from every frame, including the opaque
        // agent sandbox iframe whose window we cannot read from the parent.
        try { console.error('TT_CSP_VIOLATION ' + JSON.stringify(entry)); } catch (_) {}
    });
})();
"""

TT_ERROR_RE = re.compile(
    r"TrustedHTML|TrustedScript|TrustedScriptURL|Trusted Types|requires a Trusted|omt-trusted", re.I)


def main():
    base = server_url()
    console_errors = []
    page_errors = []
    checks = []
    auth = {"signed_in": False, "logins": 0, "logouts": 0}

    def check(condition, label):
        checks.append((bool(condition), label))
        print(("  ✓ " if condition else "  ✗ ") + label)
        if not condition:
            raise AssertionError(label)

    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        context = browser.new_context(ignore_https_errors=True)
        page = context.new_page()
        page.add_init_script(INIT_SCRIPT)

        def on_console(msg):
            text = msg.text
            if msg.type == "error":
                console_errors.append(text)
            if "TT_CSP_VIOLATION" in text or TT_ERROR_RE.search(text):
                print("    [console]", msg.type, text[:400])

        page.on("console", on_console)
        page.on("pageerror", lambda err: page_errors.append(str(err)))

        def route(r):
            parsed = urlparse(r.request.url)
            if parsed.path.startswith("/api/") or parsed.path.startswith("/auth/"):
                payload = api_payload(parsed.path, r.request.method)
                status = 200
                if parsed.path == "/auth/status" and not auth["signed_in"]:
                    status, payload = 401, {}
                elif parsed.path == "/auth/login" and r.request.method == "POST":
                    auth["logins"] += 1
                    if auth["logins"] == 1:
                        status, payload = 401, {"error": "Smoke sign-in refused"}
                    else:
                        auth["signed_in"] = True
                        payload = api_payload("/auth/status", "GET")
                elif parsed.path == "/auth/logout" and r.request.method == "POST":
                    auth["logouts"] += 1
                    auth["signed_in"] = False
                r.fulfill(status=status, content_type="application/json",
                          body=json.dumps(payload))
            else:
                r.continue_()

        page.route("**/*", route)
        try:
            context.route_web_socket("**/*", lambda ws: None)
        except AttributeError:
            pass

        def shot(name):
            page.screenshot(path=str(EVIDENCE / f"{name}.png"), full_page=False)

        def check_keyboard(field, action):
            page.focus(field)
            page.evaluate("app._applyAndroidInsets({imeVisible:true, imeBottom:260})")
            page.wait_for_function("""selectors => selectors.every(selector => {
                const element = document.querySelector(selector);
                const rect = element.getBoundingClientRect();
                return rect.top >= 0 && rect.bottom <= innerHeight - 260
                    && element.contains(document.elementFromPoint(
                        rect.left + rect.width / 2, rect.top + rect.height / 2));
            })""", arg=[field, action], timeout=3000)
            check(page.evaluate("document.activeElement.id") == field[1:],
                  f"{field} stays focused and {action} is reachable above the keyboard")

        def hide_keyboard():
            page.evaluate("app._applyAndroidInsets({imeVisible:false, imeBottom:0})")

        print("# Trusted Types browser smoke against", base)
        page.goto(base + "/terminal.html", wait_until="domcontentloaded", timeout=20000)

        if page.evaluate("() => typeof window.trustedTypes") == "undefined":
            print("SKIP: this browser has no window.trustedTypes")
            browser.close()
            return

        # Use a separate page so the expected enforcement event cannot mask
        # a policy violation during any of the application flows.
        probe = context.new_page()
        probe.route("**/*", route)
        probe.goto(base + "/terminal.html", wait_until="domcontentloaded", timeout=20000)
        # 在登录前的独立页面操作真实侧栏，避免后台会话同步替换测试列表。
        probe.wait_for_selector("#loginView", state="visible")
        probe.evaluate("""() => {
            document.getElementById('loginView').style.display = 'none';
            document.getElementById('terminalView').style.display = 'block';
            app.sessions = [{
                id: 'agent-tip', name: '会话', status: 'running', session_kind: 'acp',
                agent_state: 'awaiting_permission', pending: true,
            }];
            app.renderSessionList();
        }""")
        row = probe.locator('#sessionList [data-session-id="agent-tip"]')
        dot = row.locator(".status-badge")
        card = row.locator(".session-item-tooltip")
        dot.hover()
        card.wait_for(state="visible")
        card.locator(".tip-copy-btn").hover()
        probe.evaluate("app.renderSessionList()")
        check(card.is_visible(), "列表刷新后仍可阅读当前悬浮卡片")
        probe.mouse.move(probe.viewport_size["width"] - 1, 1)
        card.wait_for(state="hidden")
        dot.focus()
        probe.keyboard.press("Tab")
        check(card.locator(".tip-copy-btn").evaluate("el => el === document.activeElement"),
              "从会话状态圆点按 Tab 可进入复制按钮")
        probe.keyboard.press("Escape")
        check(dot.evaluate("el => el === document.activeElement") and not card.is_visible(),
              "关闭会话卡片后焦点回到状态圆点")
        probe.locator("#sidebar").evaluate("el => el.classList.add('collapsed')")
        probe.keyboard.press("Tab")
        probe.keyboard.press("Tab")
        check(row.locator(".is-approval").evaluate("""el => {
            const tip = el.querySelector('.session-activity-tooltip');
            const rect = tip.getBoundingClientRect();
            const edge = el.closest('#sidebar').getBoundingClientRect().right;
            return el === document.activeElement && getComputedStyle(tip).visibility === 'visible'
                && rect.left >= edge && rect.right <= innerWidth && tip.scrollWidth <= tip.clientWidth
                && el.closest('.session-item').querySelectorAll('[aria-hidden="false"]').length === 1;
        }"""), "折叠侧栏的审批提示显示在栏外，不截断文字、不遮挡焦点")
        probe.keyboard.press("Escape")

        enforced = probe.evaluate("""() => {
            const element = document.createElement('div');
            try {
                element.innerHTML = 'plain text';
                return false;
            } catch (error) {
                return error instanceof TypeError;
            }
        }""")
        probe.close()
        check(enforced, "page CSP rejects a plain text assignment to a Trusted Types sink")

        desktop = page.viewport_size
        page.set_viewport_size({"width": 320, "height": 560})
        page.click(".login-server-config")
        page.wait_for_selector("#serverUrlInput")
        check(page.evaluate("document.getElementById('mainArea').style.display === 'none'"),
              "editing the server address hides the main pane")
        check_keyboard("#serverUrlInput", "#serverUrlBtn")
        check_keyboard("#serverUrlInput", "#serverUrlBack")
        page.fill("#serverUrlInput", "https://unsaved.example.org/")
        page.click("#serverUrlBack")
        check(page.evaluate("document.activeElement.matches('.login-server-config') && !app._serverUrl"),
              "back restores focus without saving the edited address")
        page.fill("#loginUsername", "smoke")
        page.press("#loginUsername", "Enter")
        check(page.evaluate("document.activeElement.id === 'loginPassword'"), "Enter advances to password")
        page.fill("#loginPassword", "local smoke fixture")
        check_keyboard("#loginPassword", "#loginSubmitBtn")
        check(page.evaluate("""() => {
            const event = new KeyboardEvent('keydown', {
                bubbles: true, cancelable: true, key: 'Enter', isComposing: true,
            });
            return document.getElementById('loginPassword').dispatchEvent(event)
                && !document.getElementById('loginSubmitBtn').disabled;
        }"""), "Enter during composition leaves the form untouched")
        page.press("#loginPassword", "Enter")
        page.get_by_text("Smoke sign-in refused", exact=True).wait_for(state="visible")
        check(auth["logins"] == 1, "only confirmed input submits and the refusal is visible")
        hide_keyboard()
        page.set_viewport_size(desktop)
        page.click("#loginSubmitBtn")
        page.wait_for_selector("#terminalView", state="visible", timeout=20000)
        page.wait_for_selector("#mainArea", state="visible")
        check(auth["logins"] == 2 and not page.locator("#loginView").is_visible(),
              "accepted login renders the terminal and hides sign-in")
        shot("01-terminal")

        # 分屏时对话区域可能比窗口窄，按面板宽度检查气泡与时间。
        for width in (320, 360, 390, 1280):
            check(page.evaluate(r"""width => {
                const host = document.body.appendChild(document.createElement('div'));
                host.style.position = 'fixed';
                host.style.width = width + 'px';
                const view = new window.__omtAcpView.AcpSessionView(host, {
                    session: { agent_state: 'idle' }, historyCache: null, isMobile: width < 500,
                });
                try {
                    const emit = (seq, type, fields) => view.handleWireEvent({
                        v: 1, seq, ts: 1700000000000 + seq, event: { type, turn_id: 't', ...fields },
                    });
                    emit(1, 'user_message', { text: '好的，做完整版' });
                    emit(2, 'agent_message_chunk', { text: '```js\n' + 'x'.repeat(300) + '\n```' });
                    view.render();
                    const bubble = view.stream.querySelector('.acp-user-bubble');
                    const timestamp = () => view.stream.querySelector('.acp-assistant-card + .acp-msg-meta');
                    const started = timestamp().textContent;
                    emit(3, 'turn_done', { completed_at_ms: 1700000003401, duration_ms: 3400 });
                    view.render();

                    const stream = view.stream.getBoundingClientRect();
                    const user = bubble.getBoundingClientRect();
                    const style = getComputedStyle(bubble);
                    const contentHeight = bubble.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom);
                    const card = view.stream.querySelector('.acp-assistant-card');
                    const reply = card.getBoundingClientRect();
                    const sent = view.stream.querySelector('.acp-user-bubble + .acp-msg-meta').getBoundingClientRect();
                    const done = timestamp().getBoundingClientRect();
                    const code = view.stream.querySelector('pre');
                    const near = (a, b) => Math.abs(a - b) < 1;
                    return bubble.isConnected && bubble.textContent === '好的，做完整版'
                        && !card.querySelector('.acp-msg-meta') && view.stream.querySelectorAll('.acp-msg-meta').length === 2
                        && started && !timestamp().textContent.includes(started) && timestamp().textContent.includes('3.4s')
                        && stream.width > 0 && near(reply.width, stream.width)
                        && user.width >= 96 && user.width <= stream.width * 0.75 + 1 && near(user.right, stream.right)
                        && near(contentHeight, parseFloat(style.lineHeight))
                        && sent.top >= user.bottom && near(sent.right, user.right)
                        && done.top >= reply.bottom && near(done.left, reply.left)
                        && code.clientWidth > 0 && code.scrollWidth > code.clientWidth
                        && view.streamWrap.scrollWidth === view.streamWrap.clientWidth;
                } finally {
                    view.destroy();
                }
            }""", width), f"{width}px 宽的 Agent 对话中，短句不换行，时间在气泡外，长代码在块内滚动")

        composer = page.evaluate_handle("""() => {
            const host = document.body.appendChild(document.createElement('div'));
            host.style.position = 'fixed';
            host.style.width = '360px';
            const view = new window.__omtAcpView.AcpSessionView(host, {
                session: { agent_state: 'idle' }, historyCache: null, isMobile: true,
            });
            view.render();
            view.textarea.focus();
            return view;
        }""")
        try:
            page.keyboard.press("Tab")
            page.keyboard.press("Shift+Tab")
            for colors in ("none", "active"):
                page.emulate_media(forced_colors=colors)
                check(composer.evaluate("""view => {
                    const input = view.textarea;
                    const box = input.closest('.acp-composer-box');
                    box.getAnimations().forEach(animation => animation.finish());
                    const outer = getComputedStyle(box);
                    const focused = () => input.matches(':focus-visible')
                        && getComputedStyle(input).outlineStyle === 'none'
                        && parseFloat(outer.borderRadius) > 0
                        && (matchMedia('(forced-colors: active)').matches
                            ? outer.outlineStyle === 'solid' : outer.boxShadow !== 'none');
                    const normal = focused();
                    view.expandBtn.click();
                    const fullscreen = view.root.classList.contains('is-composer-fullscreen') && focused();
                    view.expandBtn.click();
                    return normal && fullscreen;
                }"""), f"Agent 普通和全屏输入框只在圆角外框显示键盘焦点，强制颜色模式 {colors}")
        finally:
            page.emulate_media(forced_colors="none")
            composer.evaluate("view => view.destroy()")

        # ---- settings: every tab renders through its innerHTML sinks ----
        tabs = {
            "profile": "#settDisplayName", "security": "[data-settings-logout-all]",
            "linked": "linked_accounts", "trusted": "trusted_user_devices", "identity": "#identityPubkey",
            "install": "omt_omts_source", "network": "settings_network_tab",
            "terminal": "#termFontSize", "session": "[id^=settSession][id$=Cmd]",
            "colors": "settings_colors_tab", "softkb": "settings_softkb_tab",
            "shortcuts": "#settShortcutsInApp", "advanced": "[data-act=advanced-settings-save]",
            "backup": "[data-settings-config-export]", "language": "[name=omtLanguage]",
            "agent": ".agent-settings-intro",
        }
        check(page.evaluate("""async () => {
            const app = window.app;
            await app.openSettingsTab('plan');
            const preview = document.createElement('div');
            await app._renderPlanSettings(preview);
            return app._settingsTab === 'profile'
                && document.getElementById('settingsPlanTab').style.display === 'none'
                && !!preview.querySelector('.plan-tier-row');
        }"""), "disabled billing stays hidden and its standalone template renders safely")
        for tab, marker in tabs.items():
            page.evaluate("(tab) => window.app.openSettingsTab(tab)", tab)
            host = page.locator("#settingsContent")
            if marker.startswith(("#", ".", "[")):
                content = host.locator(marker).first
            else:
                heading = page.evaluate("(key) => window.app.t(key)", marker)
                content = host.get_by_role("heading", name=heading, exact=True)
            content.wait_for(state="visible", timeout=5000)
            check(content.is_visible(), f"settings tab '{tab}' rendered its expected control")
        shot("02-settings")

        # ---- files: list / empty directory / Markdown preview ----
        page.evaluate("""() => {
            const app = window.app;
            app.currentSessionId = 'sid-smoke-1';
            app._activeFilesSessionId = 'sid-smoke-1';
            app.ws = { readyState: 1, send() {}, close() {} };
            app.terminals = app.terminals || {};
            app.terminals['sid-smoke-1'] = { ws: app.ws, ended: false };
            app.switchView('files');
            app._renderFileList([
                { name: 'README.md', is_dir: false, size: 42, mod_time: '2026-11-26T00:00:00Z' },
                { name: '<img src=x onerror=alert(3)>', is_dir: false, size: 1, mod_time: '2026-11-26T00:00:00Z' },
                { name: 'docs', is_dir: true, size: 0, mod_time: '2026-11-26T00:00:00Z' }
            ], '/');
        }""")
        check(page.evaluate("() => document.querySelectorAll('#fileList .file-item').length") == 3,
              "file list rendered rows")
        check(page.evaluate("() => document.querySelectorAll('#fileList img').length") == 0,
              "hostile file name stayed text (no <img> element)")
        page.evaluate("() => window.app._renderFileList([], '/empty')")
        check(page.evaluate("() => (document.getElementById('fileList').textContent || '').length") > 0,
              "empty directory rendered its empty state")
        page.evaluate("""() => window.app._renderFileList([
            { name: 'README.md', is_dir: false, size: 42, mod_time: '2026-11-26T00:00:00Z' }
        ], '/')""")
        page.evaluate("""() => window.app._renderViewContent(
            '# Smoke title\\n\\n[bad](javascript:alert(4))\\n\\n<img src=x onerror=alert(5)>',
            'README.md')""")
        check(page.evaluate("() => !!document.querySelector('#fileViewContent h1')"),
              "Markdown preview rendered a heading through DOMPurify TrustedHTML")
        hostile = page.evaluate("""() => ({
            scripts: document.querySelectorAll('#fileViewContent script').length,
            handlers: [...document.querySelectorAll('#fileViewContent *')]
                .filter(el => [...el.attributes].some(a => /^on/i.test(a.name))).length,
            jsLinks: document.querySelectorAll('#fileViewContent a[href^="javascript:"]').length,
            imgs: document.querySelectorAll('#fileViewContent img').length,
        })""")
        check(hostile["scripts"] == 0 and hostile["handlers"] == 0 and hostile["jsLinks"] == 0,
              f"Markdown preview kept the hostile sample inert ({hostile})")
        page.evaluate("() => window.app.switchView('terminal')")
        shot("03-files")

        # ---- new session / rename session / rename group dialogs ----
        page.evaluate("() => window.app.openNewSessionDialog()")
        page.locator("#newSessionModal").wait_for()
        check(page.locator("#newSessionModal").is_visible(), "new-session dialog is visible")
        page.keyboard.press("Escape")
        page.locator("#newSessionModal").wait_for(state="hidden")

        page.evaluate("""() => {
            const app = window.app;
            app.sessions = [{ id: 'sid-smoke-1', name: 'smoke-session', group_name: 'smoke-group' }];
            app.contextSessionId = 'sid-smoke-1';
            app.renameSession();
        }""")
        page.locator("#_promptInput").wait_for()
        check(page.locator("#_promptInput").is_visible()
              and page.input_value("#_promptInput") == "smoke-session", "rename-session input is visible")
        page.keyboard.press("Escape")
        page.locator("#_promptInput").wait_for(state="hidden")

        page.evaluate("""() => {
            const app = window.app;
            app.sessions = [{ id: 'sid-smoke-1', name: 'smoke-session', group_name: 'smoke-group' }];
            app._contextGroupName = 'smoke-group';
            app.renameGroup();
        }""")
        page.locator("#_promptInput").wait_for()
        check(page.locator("#_promptInput").is_visible()
              and page.input_value("#_promptInput") == "smoke-group", "rename-group input is visible")
        page.keyboard.press("Escape")
        page.locator("#_promptInput").wait_for(state="hidden")

        page.set_viewport_size({"width": 320, "height": 560})
        page.evaluate("""() => {
            void app.showPrompt("Rename", "Session name", {anchor: {x: 300, y: 540}});
        }""")
        check_keyboard("#_promptInput", "#_promptCancel")
        page.click("#_promptCancel")
        hide_keyboard()
        page.emulate_media(reduced_motion="reduce")
        page.evaluate("""() => {
            void app._showTofuModal({
                bootstrap: true, deviceName: 'Smoke <img src=x onerror=alert(2)>', newFp: 'abcd'.repeat(12),
            }, {gate: {ok: true}, ephemeral: {persistent: true}});
        }""")
        check_keyboard("#tofuCodeInput", "#tofuRejectBtn")
        check(page.locator(".tofu-summary img").count() == 0, "device name stays text in the trust prompt")
        page.click("#tofuRejectBtn")
        hide_keyboard()
        page.emulate_media(reduced_motion="no-preference")
        page.set_viewport_size(desktop)

        # ---- devices tab ----
        page.evaluate("async () => { window.app.switchTab('devices'); await window.app.fetchAllDevices(); }")
        check(page.evaluate("() => (document.querySelectorAll('#deviceList .device-item, #deviceList > *').length) > 0"),
              "device list rendered")
        check(page.evaluate("() => document.querySelectorAll('#deviceList img[src=\"x\"]').length") == 0,
              "hostile device name stayed text")
        shot("04-devices")

        # ---- trusted-devices page ----
        page.goto(base + "/trusted-devices.html", wait_until="domcontentloaded", timeout=20000)
        page.locator("#trustedDevicesBody tr").first.wait_for()
        check(page.evaluate("() => (document.getElementById('trustedDevicesBody').textContent || '').length") > 0,
              "trusted-devices page rendered known_hosts rows")
        check(page.evaluate("() => document.querySelectorAll('#trustedDevicesBody img').length") == 0,
              "hostile trusted-device name stayed text")
        shot("05-trusted-devices")

        # ---- admin page ----
        page.goto(base + "/admin.html", wait_until="domcontentloaded", timeout=20000)
        page.locator("#adminContent").wait_for(state="attached")
        check(page.evaluate("() => !!document.getElementById('adminContent')"),
              "admin page shell rendered")
        shot("06-admin")

        # ---- debug console: js 1+1 (CSP still blocks eval; TT must not throw) ----
        page.goto(base + "/terminal.html", wait_until="domcontentloaded", timeout=20000)
        page.wait_for_selector("#terminalView", state="visible", timeout=20000)
        page.evaluate("() => window.__omtDebug.show()")
        page.wait_for_selector(".omt-debug-input", state="visible", timeout=5000)
        page.fill(".omt-debug-input", "js 1+1")
        page.press(".omt-debug-input", "Enter")
        page.wait_for_function("""() => window.__omtDebug.entries.some(entry =>
            entry.text.includes('Dynamic evaluation is disabled'))""")
        check(page.evaluate("""() => {
            const policy = document.querySelector('meta[http-equiv="Content-Security-Policy" i]').content;
            const scripts = policy.split(';').find(rule => rule.trim().startsWith('script-src '));
            return !!scripts && !scripts.includes("'unsafe-eval'");
        }"""), "bundled script policy forbids dynamic evaluation")
        check(page.evaluate("() => !!document.getElementById('omtDebugConsole')"),
              "debug console panel exists after `js 1+1`")
        shot("07-debug-console")
        page.evaluate("""() => {
            window.__omtDebug.hide();
            window.app._setAgentEnabled(true);
            window.app.switchAgentView(true);
        }""")
        check(page.locator("#agentView .agent-composer").is_visible(), "Agent panel shows its composer")
        shot("08-agent")

        # ---- agent sandbox: srcdoc frame + data: worker run ----
        result = page.evaluate("""async () => {
            const mods = window.__omtAgentSandbox;
            if (!mods) return { error: 'agent sandbox module missing' };
            const sb = new mods.Sandbox({ onCall: async () => ({ ok: true }), timeoutMs: 20000 });
            try {
                const value = await sb.run('return 1 + 1');
                return {
                    value,
                    frames: document.querySelectorAll('iframe[sandbox="allow-scripts"]').length,
                };
            } catch (e) {
                return { error: String(e && e.message || e) };
            } finally {
                try { sb.terminate(); } catch (_) {}
            }
        }""")
        check(result.get("value") == 2, f"agent sandbox worker returned 1+1=2 ({result})")
        check(result.get("frames", 0) >= 1, "agent sandbox srcdoc iframe was created")
        second = context.new_page()
        second.route("**/*", route)
        second.goto(base + "/terminal.html", wait_until="domcontentloaded", timeout=20000)
        second.wait_for_selector("#terminalView", state="visible")
        check(second.evaluate("""() => {
            const app = window.app;
            if (!app._loadIdentity()) return false;
            app._generateIdentityKey = () => new Promise(resolve => {
                window.finishSmokeKeygen = () => resolve({ publicKey: 'smoke', privateKeyJwk: {} });
            });
            window.smokeKeygen = app._createIdentity('smoke').then(
                () => 'published', error => error.message);
            return !!app._identity && app._cryptoReady;
        }"""), "a second tab has the same loaded identity and pending key generation")
        page.evaluate("""() => {
            window.app.switchAgentView(false);
            localStorage.setItem('files_neighbour_app', 'retain');
            const app = window.app;
            app._loadIdentity();
            app._remoteApiMode = true;
            app._serverUrl = location.origin;
            void app.doLogout();
        }""")
        page.click("#_logoutChoiceClear")
        page.wait_for_selector("#serverUrlInput", state="visible")
        check(not page.locator("#loginUsername").is_visible(),
              "a static mirror asks for an omts address before sign-in")
        check(auth["logouts"] == 1 and page.evaluate("""() =>
            window.app._identity === null &&
            !window.app._cryptoReady &&
            sessionStorage.getItem('omt_crypto_ready') === null &&
            localStorage.getItem('omt_identity') === null &&
            localStorage.getItem('files_neighbour_app') === 'retain'
        """), "clear and sign out removes the loaded identity while preserving the adjacent app key")
        second.wait_for_function("""() => window.app._identity === null &&
            !window.app._cryptoReady && sessionStorage.getItem('omt_crypto_ready') === null""")
        check(second.evaluate("""async () => {
            window.finishSmokeKeygen();
            return await window.smokeKeygen === 'login flow superseded'
                && localStorage.getItem('omt_identity') === null;
        }"""), "the other tab drops its key and cannot publish the pending identity")
        second.close()
        shot("09-signed-out")

        # ---- global TT assertions ----
        violations = page.evaluate("() => window.__ttViolations || []")
        tt_console = [e for e in console_errors if TT_ERROR_RE.search(e)]
        page_errors_tt = [e for e in page_errors if TT_ERROR_RE.search(e)]

        unexpected_console = [e for e in console_errors if "TT_CSP_VIOLATION" in e]
        check(not violations, f"no securitypolicyviolation events ({violations[:3]})")
        check(not unexpected_console, f"no CSP violations from any frame ({unexpected_console[:2]})")
        check(len(tt_console) == 0, f"zero Trusted Types console errors ({tt_console[:2]})")
        check(len(page_errors_tt) == 0, f"zero Trusted Types page errors ({page_errors_tt[:2]})")

        (EVIDENCE / "console-errors.log").write_text(
            "\n".join(console_errors) + "\n", encoding="utf-8")
        (EVIDENCE / "page-errors.log").write_text(
            "\n".join(page_errors) + "\n", encoding="utf-8")
        (EVIDENCE / "csp-violations.json").write_text(
            json.dumps(violations, indent=2), encoding="utf-8")
        browser.close()

    passed = sum(1 for ok, _ in checks if ok)
    print(f"\nPASS: {passed}/{len(checks)} checks; evidence in {EVIDENCE}")


if __name__ == "__main__":
    try:
        main()
    except AssertionError as exc:
        print(f"\nFAIL: {exc}", file=sys.stderr)
        sys.exit(1)
    except Exception as exc:  # noqa: BLE001 - report the real failure, not a traceback-only exit
        print(f"\nFAIL: {type(exc).__name__}: {exc}", file=sys.stderr)
        raise
