#!/usr/bin/env python3
"""Offline lifecycle/security regressions; no environment or credentials required.

python3 tests/test_debug_oauth.py [--web-root /path/to/omta/web]
"""

import argparse
import concurrent.futures
import http.client
import json
import os
import re
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch
from urllib.parse import parse_qs, urlencode, urlsplit

import debug_oauth as tool
from debug_oauth_pin import expression

SESSION = "00000000-0000-4000-8000-000000000001"
ENV = {"OMT_ENV_NAME": "test/example", "OMT_ENV_ROLE": "testing",
       "OMT_ENV_PUBLIC_URL": "https://app.example.com/debug", "SC_CRYPTO_SECRET": "test-only"}
WEB = Path(__file__).resolve().parents[1] / "web"


def config(deadline=1000):
    return tool.new_config(ENV, SESSION, deadline, 0, "/srv/nginx/debug.location", "nginx")


class IssuerTests(unittest.TestCase):
    def setUp(self):
        self.now = 100
        self.cfg = config()
        self.server = tool.Issuer(self.cfg, lambda: self.now)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()

    def request(self, path, data=None, headers=None):
        conn = http.client.HTTPConnection(*self.server.server_address, timeout=3)
        body = urlencode(data) if data is not None else None
        conn.request("POST" if data is not None else "GET", path, body=body, headers=headers or {})
        response = conn.getresponse()
        result = response.status, dict(response.getheaders()), response.read().decode()
        conn.close()
        return result

    def authorize_query(self, **overrides):
        q = {"client_id": self.cfg["client_id"], "redirect_uri": self.cfg["callback"],
             "response_type": "code", "state": "a" * 64, "scope": "read:user"}
        q.update(overrides)
        return "/authorize?" + urlencode(q)

    def form(self):
        status, headers, body = self.request(self.authorize_query())
        self.assertEqual(status, 200)
        self.assertEqual(headers["Cache-Control"], "no-store")
        self.assertIn(self.cfg["authorize_origin"] + "/authorize", body)
        return re.search(r'name="csrf" value="([^"]+)"', body)[1]

    def code(self):
        csrf = self.form()
        status, headers, _ = self.request("/authorize", {"csrf": csrf, "password": self.cfg["password"]})
        self.assertEqual(status, 303)
        callback = urlsplit(headers["Location"])
        self.assertEqual(callback.scheme + "://" + callback.netloc + callback.path, self.cfg["callback"])
        q = parse_qs(callback.query)
        self.assertEqual(q["state"], ["a" * 64])
        return q["code"][0]

    def token_data(self, code, **overrides):
        q = {"code": code, "client_id": self.cfg["client_id"], "client_secret": self.cfg["client_secret"],
             "redirect_uri": self.cfg["callback"]}
        q.update(overrides)
        return q

    def test_one_signin_code_token_and_replay(self):
        code = self.code()
        self.assertEqual(self.request(self.authorize_query())[0], 403)
        status, _, body = self.request("/token", self.token_data(code))
        self.assertEqual(status, 200)
        token = json.loads(body)["access_token"]
        status, _, identity = self.request("/user", headers={"Authorization": "Bearer " + token})
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(identity)["id"], self.cfg["external_id"])
        self.assertEqual(self.request("/token", self.token_data(code))[0], 400)
        self.now += 121
        self.assertEqual(self.request("/user", headers={"Authorization": "Bearer " + token})[0], 401)

    def test_wrong_secret_does_not_consume_code(self):
        code = self.code()
        self.assertEqual(self.request("/token", self.token_data(code, client_secret="bad"))[0], 401)
        self.assertEqual(self.request("/token", self.token_data(code))[0], 200)

    def test_wrong_callback_consumes_code(self):
        code = self.code()
        self.assertEqual(self.request("/token", self.token_data(code, redirect_uri="https://evil.example/"))[0], 400)
        self.assertEqual(self.request("/token", self.token_data(code))[0], 400)

    def test_duplicate_critical_parameters_rejected(self):
        self.assertEqual(self.request(self.authorize_query() + "&client_id=bad")[0], 400)
        self.assertEqual(self.request(self.authorize_query() + "&state=" + "b" * 64)[0], 400)
        self.assertEqual(self.request("/token", [("client_id", "a"), ("client_id", "b")])[0], 400)

    def test_callback_client_and_state_pinned(self):
        for kw in ({"client_id": "bad"}, {"redirect_uri": "https://evil.example/"},
                   {"response_type": "token"}, {"state": "x" * 64}, {"state": "a" * 63}):
            self.assertEqual(self.request(self.authorize_query(**kw))[0], 400)

    def test_password_csrf_and_expiry(self):
        csrf = self.form()
        self.assertEqual(self.request("/authorize", {"csrf": csrf, "password": "错误"})[0], 403)
        self.assertEqual(self.request("/authorize", {"csrf": csrf, "password": self.cfg["password"]})[0], 403)
        csrf = self.form()
        self.now += 121
        self.assertEqual(self.request("/authorize", {"csrf": csrf, "password": self.cfg["password"]})[0], 403)
        self.assertEqual(self.request("/authorize", {"csrf": "missing", "password": self.cfg["password"]})[0], 403)

    def test_code_and_global_expiry(self):
        code = self.code()
        self.now += 61
        self.assertEqual(self.request("/token", self.token_data(code))[0], 400)
        self.now = self.cfg["deadline"]
        for path, data in (("/health", None), ("/user", None), ("/token", self.token_data(code))):
            self.assertEqual(self.request(path, data)[0], 410)

    def test_revoked_issuer_refuses_all_requests(self):
        code = self.code()
        self.server.revoked = True
        self.assertEqual(self.request("/token", self.token_data(code))[0], 410)
        self.assertEqual(self.request("/health")[0], 410)

    def test_parallel_exchange_has_one_winner(self):
        code = self.code()
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            statuses = list(pool.map(lambda _: self.request("/token", self.token_data(code))[0], range(2)))
        self.assertEqual(sorted(statuses), [200, 400])


class GuardTests(unittest.TestCase):
    def test_production_needs_fresh_exact_grant(self):
        env = {**ENV, "OMT_ENV_NAME": "prod/example", "OMT_ENV_ROLE": "production"}
        grant = {"environment": env["OMT_ENV_NAME"], "public_url": env["OMT_ENV_PUBLIC_URL"],
                 "session_id": SESSION, "scope": "temporary-oauth-login", "purpose": "UI investigation",
                 "expires_at": 1200}
        self.assertEqual(tool.authorize(env, SESSION, 300, grant, now=1000), 1200)
        for invalid in (None, {**grant, "environment": "test/example"}, {**grant, "session_id": str(tool.uuid.uuid4())},
                        {**grant, "expires_at": 999}, {**grant, "expires_at": 5000}, {**grant, "scope": "all"},
                        {**grant, "purpose": ""}):
            with self.assertRaises(tool.DebugError):
                tool.authorize(env, SESSION, 300, invalid, now=1000)

    def test_testing_ttl_unknown_role_and_environment_match(self):
        self.assertEqual(tool.authorize(ENV, SESSION, 60, None, now=100), 160)
        for ttl in (0, 29, 3601):
            with self.assertRaises(tool.DebugError):
                tool.authorize(ENV, SESSION, ttl, None)
        with self.assertRaises(tool.DebugError):
            tool.authorize({**ENV, "OMT_ENV_ROLE": "unknown"}, SESSION, 60, None)
        with self.assertRaises(tool.DebugError):
            tool.check_state({**ENV, "OMT_ENV_NAME": "prod/example"}, config())

    def test_private_state_exclusive_atomic_and_symlink_safe(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "state.json"
            tool.save_state(path, {"phase": "prepared"}, create=True)
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            with self.assertRaises(FileExistsError):
                tool.save_state(path, {}, create=True)
            tool.save_state(path, {"phase": "active"})
            self.assertEqual(tool.private_json(path)["phase"], "active")
            path.chmod(0o644)
            with self.assertRaises(tool.DebugError):
                tool.private_json(path)
            link = Path(tmp) / "link.json"
            link.symlink_to(path)
            with self.assertRaises(tool.DebugError):
                tool.save_state(link, {})

    def test_route_only_removes_owned_unmodified_block(self):
        segment = tool.route_segment(config())
        original = "# other config\nlocation /other/ {}\n"
        mounted = tool.change_route_text(original, segment, False)
        self.assertEqual(tool.change_route_text(mounted + "# new edit\n", segment, True), original + "# new edit\n")
        self.assertEqual(tool.change_route_text(original, segment, True), original)
        with self.assertRaises(tool.DebugError):
            tool.change_route_text(mounted, segment, False)
        with self.assertRaises(tool.DebugError):
            tool.change_route_text(mounted.replace("access_log off", "access_log on"), segment, True)
        full = "http { server {\n    # debug anchor\n} }\n"
        inserted = tool.change_route_text(full, segment, False, "    # debug anchor")
        self.assertIn(segment + "    # debug anchor", inserted)
        self.assertEqual(tool.change_route_text(inserted, segment, True), full)
        with self.assertRaises(tool.DebugError):
            tool.change_route_text(full, segment, False, "missing")


class FakeDB:
    def __init__(self, cfg, provider=True, links=None):
        self.cfg = cfg
        self.provider = {"app_id": cfg["client_id"]} if provider else None
        self.links = links if links is not None else [{"id": cfg["link_id"], "user_id": cfg["user_id"]}]
        self.calls = []
        self.commit, self.rollback, self.close = Mock(), Mock(), Mock()

    def cursor(self):
        return self

    def __enter__(self):
        return self

    def __exit__(self, *_):
        pass

    def execute(self, sql, args=None):
        self.calls.append((sql, args))

    def fetchone(self):
        return self.provider

    def fetchall(self):
        return self.links


class LifecycleTests(unittest.TestCase):
    def test_unmount_checks_owner_before_deleting(self):
        cfg = {**config(), "user_id": "test-user"}
        db = FakeDB(cfg)
        tool.unmount(db, cfg)
        self.assertIn((cfg["link_id"], cfg["provider_id"], cfg["user_id"]), [args for _, args in db.calls])
        db.commit.assert_called_once()
        for other in (FakeDB(cfg, links=[{"id": "unrelated", "user_id": cfg["user_id"]}]), FakeDB(cfg)):
            if other.links[0]["id"] == cfg["link_id"]:
                other.provider["app_id"] = "changed-owner"
            with self.assertRaises(tool.DebugError):
                tool.unmount(other, cfg)
            self.assertFalse(any(sql.startswith("DELETE") for sql, _ in other.calls))
            other.commit.assert_not_called()
        empty = FakeDB(cfg, provider=False, links=[])
        tool.unmount(empty, cfg)  # Idempotent crash recovery.

    def test_cleanup_keeps_credentials_until_route_removed(self):
        cfg = {**config(), "user_id": "test-user"}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "state.json"
            tool.save_state(path, cfg, create=True)
            with patch.object(tool, "route", side_effect=tool.DebugError("route failed")):
                with self.assertRaises(tool.DebugError):
                    tool.clean(ENV, cfg, path, FakeDB(cfg))
            self.assertIn("client_secret", tool.private_json(path))
            with patch.object(tool, "route"):
                tool.clean(ENV, cfg, path, FakeDB(cfg, provider=False, links=[]))
            saved = tool.private_json(path)
            self.assertEqual(saved["phase"], "cleaned")
            self.assertNotIn("client_secret", saved)
            self.assertNotIn("password", saved)

    def test_failed_mount_rolls_back_and_cleans_up(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = {**ENV, "OMT_ENV_NAME": "prod/example", "OMT_ENV_ROLE": "production"}
            grant_path = Path(tmp) / "grant.json"
            tool.save_state(grant_path, {"environment": env["OMT_ENV_NAME"], "public_url": env["OMT_ENV_PUBLIC_URL"],
                                        "session_id": SESSION, "scope": "temporary-oauth-login", "purpose": "test",
                                        "expires_at": time.time() + 120}, create=True)
            args = SimpleNamespace(session=SESSION, ttl=60, authorization_file=None,
                                   nginx_location_file="/srv/nginx/debug.location", nginx_container="nginx",
                                   run_dir=str(Path(tmp) / "run"), issuer_port=None, remote_port=None)
            cfg = {**config(time.time() + 60), "user_id": "test-user"}
            cfg["environment"] = env["OMT_ENV_NAME"]
            args.authorization_file = str(grant_path)
            db = FakeDB(cfg, provider=False, links=[])
            proc = Mock()
            with patch.object(tool, "new_config", return_value=cfg), patch.object(tool, "start_tunnel", return_value=(proc, 1)), \
                    patch.object(tool, "connect_db", return_value=db), patch.object(tool, "route") as route, \
                    patch.object(tool, "mount", side_effect=RuntimeError("simulated insert failure")), \
                    patch.dict(os.environ, {"SC_CRYPTO_SECRET": "test-only"}):
                with self.assertRaises(RuntimeError):
                    tool.run(env, args)
            self.assertFalse(grant_path.exists(), "A production grant must not be reusable after a failed run")
            db.rollback.assert_called_once()
            db.close.assert_called_once()
            proc.terminate.assert_called_once()
            self.assertEqual(route.call_count, 2)
            self.assertTrue(route.call_args.kwargs["remove"])
            self.assertEqual(tool.private_json(Path(args.run_dir) / "state.json")["phase"], "cleaned")

    def test_expiry_stops_and_cleans(self):
        with tempfile.TemporaryDirectory() as tmp:
            args = SimpleNamespace(session=SESSION, ttl=60, authorization_file=None,
                                   nginx_location_file="/srv/nginx/debug.location", nginx_container="nginx",
                                   run_dir=str(Path(tmp) / "run"), issuer_port=None, remote_port=None)
            cfg = {**config(time.time() + 0.01), "user_id": "test-user"}
            db = FakeDB(cfg)
            proc = Mock()
            proc.poll.return_value = None
            with patch.object(tool, "authorize", return_value=cfg["deadline"]), \
                    patch.object(tool, "new_config", return_value=cfg), patch.object(tool, "start_tunnel", return_value=(proc, 1)), \
                    patch.object(tool, "connect_db", return_value=db), patch.object(tool, "route"), \
                    patch.object(tool, "mount"), patch.dict(os.environ, {"SC_CRYPTO_SECRET": "test-only"}):
                tool.run(ENV, args)
            self.assertEqual(tool.private_json(Path(args.run_dir) / "state.json")["phase"], "cleaned")

    def test_nginx_validate_failure_restores_original(self):
        cfg = config()
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "include.conf"
            original = "# original\n"
            path.write_text(original)
            cfg["nginx_path"] = str(path)
            with patch.object(tool, "ssh_target", return_value="example"):
                def remote_simulator(*_, **kwargs):
                    # Execute the actual generated remote program; fake only docker.
                    namespace = {"__name__": "__main__"}
                    with patch("subprocess.run", side_effect=[subprocess.CalledProcessError(1, "nginx"), Mock()]):
                        with self.assertRaises(SystemExit):
                            exec(kwargs["input"], namespace)
                    return SimpleNamespace(returncode=1)
                with patch.object(tool.subprocess, "run", side_effect=remote_simulator):
                    with self.assertRaises(tool.DebugError):
                        tool.route(ENV, cfg)
            self.assertEqual(path.read_text(), original)


class PinTests(unittest.TestCase):
    def test_real_omta_validator_remains_strict_and_restores(self):
        source = WEB / "src/js/oauth_trust.js"
        self.assertTrue(source.exists(), "Run in integration view, or pass --web-root")
        cfg = config(time.time() + 120)
        program = re.sub(r"^export ", "", source.read_text(), flags=re.M)
        program += "\nconst assert = require('node:assert/strict');\n"
        program += "global.window = {app: {_nativeIdentityBridge:true, _serverUrl:" + json.dumps(cfg["public_url"]) + "}};\n"
        program += "window.__omtOAuthTrust = {validateOAuthAuthorizeUrl}; const original = window.__omtOAuthTrust;\n"
        program += "let restoreTimer; global.setTimeout = f => {restoreTimer=f; return 1;}; global.clearTimeout=()=>{};\n"
        program += "assert.equal(" + expression(cfg) + ", true);\n"
        program += "const cfg = " + json.dumps(cfg) + ";\n"
        program += r"""
const expected = {providerId:cfg.provider_id, providerType:'github', callbackUrl:cfg.callback, state:'a'.repeat(64)};
const url = new URL(cfg.authorize_origin + '/authorize');
url.search = new URLSearchParams({client_id:cfg.client_id, redirect_uri:cfg.callback,
    response_type:'code', scope:'read:user', state:expected.state});
const validate = (raw, e=expected) => window.__omtOAuthTrust.validateOAuthAuthorizeUrl(raw, e);
assert.equal(validate(url).authorizationOrigin, url.origin);
assert.throws(() => original.validateOAuthAuthorizeUrl(url, expected));
for (const [key,value] of [['state','bad'],['redirect_uri','https://evil.example/'],['client_id','bad']]) {
    const changed = new URL(url); changed.searchParams.set(key,value); assert.throws(() => validate(changed));
}
const dup = new URL(url); dup.searchParams.append('client_id',cfg.client_id); assert.throws(() => validate(dup));
const wrong = new URL(url); wrong.pathname += '/wrong'; assert.throws(() => validate(wrong));
assert.throws(() => validate(url,{...expected,providerType:'google'}));
assert.throws(() => validate(url,{...expected,providerId:'another'}));
restoreTimer(); assert.equal(window.__omtOAuthTrust, original); assert.equal(window.__omtDebugOAuthPin, undefined);
"""
        program += "assert.equal(" + expression(cfg) + ", true);\n"
        program += "assert.equal(" + expression(cfg, remove=True) + ", true);\n"
        program += "assert.equal(window.__omtOAuthTrust, original);\n"
        result = subprocess.run(["node", "-"], input=program, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--web-root", type=Path, default=WEB)
    args, rest = parser.parse_known_args()
    WEB = args.web_root
    unittest.main(argv=[__file__, *rest])
