import os
import re
import shlex
import subprocess
import sys
import time
import uuid
from pathlib import Path
from urllib.parse import urlsplit

import requests


DEFAULT_E2E_DEVICE_NAME = "e2e-lab"


def resolve_linux_client_target(process_env, loaded_env, default_name=DEFAULT_E2E_DEVICE_NAME):
    target_id = process_env.get("OMT_E2E_DEVICE_ID") or loaded_env.get("OMT_E2E_LINUX_DEVICE_ID")
    target_name = (
        process_env.get("OMT_E2E_DEVICE_NAME")
        or loaded_env.get("OMT_E2E_LINUX_DEVICE_NAME")
        or default_name
    )
    return target_name, target_id


def select_linux_client(clients, target_name=DEFAULT_E2E_DEVICE_NAME, target_id=None):
    # When an explicit device ID is targeted, never fall back to device_name
    # or another Linux device if that ID is missing/offline.
    if target_id:
        return next((c for c in clients if c.get("device_id") == target_id), None)
    if target_name:
        return next(
            (
                c
                for c in clients
                if c.get("device_name") == target_name and c.get("client_os") == "linux"
            ),
            None,
        )
    linux = [c for c in clients if c.get("client_os") == "linux"]
    return linux[0] if linux else None


def ssh_pubkey_body(pubkey):
    parts = pubkey.strip().split()
    if len(parts) < 2 or not parts[0].startswith("ssh-"):
        raise ValueError(f"invalid SSH public key: {pubkey!r}")
    return parts[1]


def build_authorize_pubkey_command(pubkey, comment_label):
    line = pubkey.strip()
    if len(line.split()) < 3 and comment_label:
        line = f"{line} {comment_label}"
    body = ssh_pubkey_body(line)
    body_q = shlex.quote(body)
    line_q = shlex.quote(line)
    return (
        "mkdir -p ~/.ssh && chmod 700 ~/.ssh && "
        "touch ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys && "
        "("
        f"BODY={body_q} "
        "awk 'NF >= 2 && $2 == ENVIRON[\"BODY\"] { found=1; exit } "
        "END { exit found ? 0 : 1 }' ~/.ssh/authorized_keys >/dev/null 2>&1 || "
        f"printf '%s\\n' {line_q} >> ~/.ssh/authorized_keys"
        ")"
    )


# --- Session cookie of a test-token login (issue #16 B1-05) -----------------
# omts picks the cookie's name from its own configuration: behind https it is
# `__Host-jwt_token` (a sibling subdomain cannot plant one), on a plain-http
# deployment it stays `jwt_token`. Scripts must therefore not hardcode the
# name. Read it back with `session_cookie`; where a request cannot use the
# session's cookie jar (a WebSocket handshake header, a curl cookie file),
# derive it with `session_cookie_name(base)`.
SESSION_COOKIE_NAMES = ("__Host-jwt_token", "jwt_token")


def session_cookie(jar):
    """`(name, value)` of the session cookie the server set, else `(None, None)`."""
    for name in SESSION_COOKIE_NAMES:
        value = jar.get(name)
        if value:
            return name, value
    return None, None


def session_cookie_name(base):
    """The session cookie name of the deployment behind `base`."""
    if urlsplit(base).scheme == "https":
        return SESSION_COOKIE_NAMES[0]
    return SESSION_COOKIE_NAMES[1]


def new_api_session(base):
    """A `requests` session that identifies like a page served from `base`.

    omts refuses a POST / PUT / PATCH / DELETE that rides the session cookie
    without an `Origin` it serves (issue #16 B1-04). A browser adds the
    header by itself; a session that logs in through `/auth/test` and then
    writes has to.
    """
    session = requests.Session()
    session.headers["Origin"] = "{0.scheme}://{0.netloc}".format(urlsplit(base))
    return session


def load_env(env_name):
    loader = Path(__file__).resolve().parent.parent / "scripts/load-env.sh"
    exports = subprocess.check_output(
        ["bash", "-c", 'exports="$(bash "$1" "$2")" && eval "$exports" && env -0',
         "load-env", str(loader), env_name],
        env={key: value for key, value in os.environ.items()
             if not key.startswith(("OMT_ENV_", "OMT_E2E_LINUX_"))},
        text=True,
    )
    return dict(item.split("=", 1) for item in exports.split("\0") if item)


def browser_test_env():
    name = (sys.argv[1] if len(sys.argv) > 1 else
            os.getenv("OMT_ENV_NAME") or os.getenv("OMT_E2E_ENV"))
    if not name or name.count("/") != 1 or not all(name.split("/")):
        raise SystemExit("specify the testing environment as <family>/<env>")
    env = load_env(name)
    if env.get("OMT_ENV_ROLE") != "testing" or env.get("OMT_ENV_NAME") != name:
        raise SystemExit("browser E2E requires the selected role=testing environment")
    if not (env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")):
        raise SystemExit("testing environment has no test auth token")
    return env


def open_test_api_session(base, token):
    http = new_api_session(base)
    http.verify = False
    try:
        auth = http.get(f"{base}/auth/test", params={"token": token},
                        allow_redirects=False, timeout=10)
    except requests.RequestException:
        http.close()
        raise RuntimeError("test auth request failed") from None
    if auth.status_code != 302 or not session_cookie(http.cookies)[1]:
        http.close()
        raise RuntimeError(f"test auth did not issue a session cookie (HTTP {auth.status_code})")
    return http


def bypass_proxy_for(base):
    host = urlsplit(base).hostname
    entries = os.environ.get("NO_PROXY", os.environ.get("no_proxy", "")).split(",")
    if host and host not in entries:
        entries.append(host)
    os.environ["NO_PROXY"] = os.environ["no_proxy"] = ",".join(filter(None, entries))


def run_on_test_device(target, *command, input=None):
    try:
        result = subprocess.run(
            ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", "--", target,
             shlex.join(command)], input=input, text=True, capture_output=True, timeout=30,
        )
    except (OSError, subprocess.TimeoutExpired):
        raise RuntimeError("SSH command on the registered Linux test device failed") from None
    if result.returncode:
        raise RuntimeError(f"SSH command on the registered Linux test device failed (exit {result.returncode})")
    return result.stdout


def registered_linux_device(env, http):
    base = env["OMT_ENV_PUBLIC_URL"].rstrip("/")
    host = env.get("OMT_E2E_LINUX_HOST")
    user = env.get("OMT_E2E_LINUX_USER")
    home = env.get("OMT_E2E_LINUX_HOME")
    name, device_id = resolve_linux_client_target(os.environ, env, default_name=None)
    if not all((host, user, home)) or not (name or device_id):
        raise RuntimeError("register the Linux test account, omtc directory and device in the environment")
    target = f"{user}@{host}"
    clients = http.get(f"{base}/api/v1/terminal/clients", timeout=10)
    clients.raise_for_status()
    linux = select_linux_client(clients.json(), target_name=name, target_id=device_id)
    if not linux or linux.get("client_os") != "linux":
        raise RuntimeError("the configured Linux E2E device is not online")
    matches = run_on_test_device(target, "python3", "-", home, base, linux["device_id"], input="""
from pathlib import Path
import sys

state = Path(sys.argv[1])
if not state.is_absolute() or state.resolve() != (Path.home() / '.omt').resolve():
    raise SystemExit(2)
config = {}
for line in (state / 'client.conf').read_text().splitlines():
    key, sep, value = line.strip().partition('=')
    if sep and key.strip() in ('device_id', 'server_url_cache'):
        config[key.strip()] = value.strip()
print('match' if config.get('device_id') == sys.argv[3]
      and config.get('server_url_cache', '').rstrip('/') == sys.argv[2] else 'mismatch')
""")
    if matches.strip() != "match":
        raise RuntimeError("the Linux omtc client.conf does not match the selected URL and online device")
    return target, home, linux


def node_aware_request(
    sess: requests.Session,
    method: str,
    base: str,
    path: str,
    **kwargs,
) -> requests.Response:
    """Mirror omta's one-shot 421 wrong_node retry for multi-node E2E."""
    response = sess.request(method, f"{base}{path}", **kwargs)
    if response.status_code != 421:
        return response
    try:
        node_id = int(response.json().get("node_id") or 0)
    except (TypeError, ValueError, requests.exceptions.JSONDecodeError):
        return response
    if node_id <= 0:
        return response
    return sess.request(method, f"{base}/n{node_id}{path}", **kwargs)


def delete_test_session(http, base, session_id):
    path = f"/api/v1/terminal/sessions/{session_id}"

    def request_delete(timeout):
        response = node_aware_request(
            http, "DELETE", base, path, allow_redirects=False, timeout=timeout,
        )
        if response.status_code == 404 and response.json().get("error") == "not_found":
            return "absent"
        response.raise_for_status()
        status = response.json().get("status")
        if response.status_code != 200 or status not in ("deleted", "pending_close"):
            raise RuntimeError(f"unexpected DELETE response for test session {session_id}")
        return status

    status = request_delete(10)
    if status == "absent":
        return
    deadline = time.monotonic() + 15
    device_online = None
    while (remaining := deadline - time.monotonic()) > 0:
        # The routing endpoint still sees rows hidden as pending_close.
        route = http.get(f"{base}{path}/node", allow_redirects=False, timeout=min(5, remaining))
        if route.status_code == 404 and route.json().get("error") == "not_found":
            return
        route.raise_for_status()
        device_online = route.json().get("device_online")
        if route.status_code != 200 or type(device_online) is not bool:
            raise RuntimeError(f"unexpected node response for test session {session_id}")

        # An exit racing with DELETE may leave a visible terminal row.
        remaining = deadline - time.monotonic()
        if status == "pending_close" and remaining > 0:
            session = http.get(base + path, allow_redirects=False, timeout=min(5, remaining))
            if session.status_code != 404:
                session.raise_for_status()
                if session.status_code != 200:
                    raise RuntimeError(f"unexpected GET response for test session {session_id}")
                remaining = deadline - time.monotonic()
                if session.json().get("status") in ("exited", "lost", "error") and remaining > 0:
                    status = request_delete(min(5, remaining))
                    if status == "absent":
                        return
        time.sleep(min(0.25, max(0, deadline - time.monotonic())))
    if status == "pending_close" and device_online is False:
        raise RuntimeError(f"test session {session_id} is still pending_close with omtc offline")
    raise RuntimeError(f"omts did not confirm deletion of test session {session_id} ({status})")


def post_test_session(http, base, device, name):
    response = http.post(f"{base}/api/v1/terminal/sessions", json={
        "device_id": device["device_id"], "client_key": device["client_key"],
        "cmd": "bash", "args": "-i", "name": name, "cols": 120, "rows": 40,
    }, timeout=10)
    response.raise_for_status()
    return response.json()["id"]


def create_test_session(stack, http, base, device, name):
    session_id = post_test_session(http, base, device, name)
    stack.callback(delete_test_session, http, base, session_id)
    return session_id


def wait_for_running_session(http, base, session_id):
    """Wait for omts to receive the holder's PTY start confirmation."""
    url = f"{base}/api/v1/terminal/sessions/{session_id}"
    deadline = time.monotonic() + 15
    while (remaining := deadline - time.monotonic()) > 0:
        response = http.get(url, allow_redirects=False, timeout=min(5, remaining))
        response.raise_for_status()
        status = response.json().get("status")
        if status == "running":
            return
        if status != "starting":
            raise RuntimeError(f"test session {session_id} became {status} before the PTY was ready")
        time.sleep(min(0.25, max(0, deadline - time.monotonic())))
    raise RuntimeError(f"omts did not confirm the PTY started for test session {session_id}")


_UPDATE_AUTHORIZED_KEYS = """
import fcntl
import os
from pathlib import Path
import sys

action, key, tag = sys.argv[1:]
key = key.encode('ascii')
tag = tag.encode('ascii')
path = Path.home() / '.ssh' / 'authorized_keys'
if action == 'add':
    path.parent.mkdir(mode=0o700, exist_ok=True)
try:
    flags = os.O_RDWR | (os.O_CREAT if action == 'add' else 0)
    fd = os.open(path, flags, 0o600)
except FileNotFoundError:
    if action == 'remove':
        sys.exit(0)
    raise
with os.fdopen(fd, 'r+b') as file:
    fcntl.flock(file, fcntl.LOCK_EX)
    content = file.read()
    if action == 'add':
        algorithm, body = key.split()
        if any(not line.lstrip().startswith(b'#') and
               any(fields[i:i+2] == [algorithm, body] for i in range(len(fields) - 1))
               for line in content.splitlines() for fields in [line.split()]):
            sys.exit(0)
        separator = b'\\n' if content and not content.endswith(b'\\n') else b''
        ending = b'-separator' if separator else b''
        file.write(separator + key + b' ' + tag + ending + b'\\n')
    else:
        lines = content.splitlines(keepends=True)
        for index, line in enumerate(lines):
            normal = key + b' ' + tag + b'\\n'
            continued = key + b' ' + tag + b'-separator\\n'
            if line not in (normal, continued):
                continue
            if line == continued and index == len(lines) - 1 and index:
                lines[index - 1] = lines[index - 1].removesuffix(b'\\n')
            file.seek(0)
            file.write(b''.join(lines[:index] + lines[index + 1:]))
            file.truncate()
            break
"""


def authorize_browser(stack, page, target):
    pubkey = page.evaluate("""async () => {
        if (!app.cryptoReady) await app._createIdentity('omt-browser-e2e', undefined, 'ed25519');
        return await app._getIdentityPublicKeySSH();
    }""")
    key = " ".join((pubkey or "").split()[:2])
    if not re.fullmatch(r"(?:ssh-ed25519|ecdsa-sha2-nistp384) [A-Za-z0-9+/]+={0,2}", key):
        raise RuntimeError("omta did not provide an SSH public key")
    tag = f"omt-browser-e2e-{uuid.uuid4().hex}"
    stack.callback(run_on_test_device, target, "python3", "-", "remove", key, tag,
                   input=_UPDATE_AUTHORIZED_KEYS)
    run_on_test_device(target, "python3", "-", "add", key, tag, input=_UPDATE_AUTHORIZED_KEYS)


def attach_with_device_trust(page, session_id, device_id, name, target, home, *, fresh=False):
    if fresh and not page.evaluate("() => Object.keys(app._knownHostsLoad()).length === 0"):
        raise RuntimeError("first-trust E2E must start with an empty known-hosts list")

    page.evaluate("async () => { await app.fetchSessions(); }")
    page.wait_for_function("sid => app.sessions.some(s => s.id === sid)", arg=session_id)
    page.evaluate("""({sid, deviceId, name}) => {
        app._registerLocalCreate(sid, {cmd: 'bash', args: '-i', cwd: '', deviceId, name});
        app.connectTerminal(sid);
    }""", {"sid": session_id, "deviceId": device_id, "name": name})
    dialog = page.locator('[data-dialog="tofu-ceremony"]')
    page.wait_for_function("""sid => app.terminals[sid]?.e2eReady === true
        || document.querySelector('[data-dialog="tofu-ceremony"]')""", arg=session_id)
    if dialog.is_visible():
        confirm_device_trust(page, device_id, target, home, fresh=fresh)
    elif fresh:
        raise RuntimeError("first-trust E2E did not open the TOFU dialog")
    page.wait_for_function("sid => app.terminals[sid]?.e2eReady === true", arg=session_id)


def confirm_device_trust(page, device_id, target, home, *, fresh):
    dialog = page.locator('[data-dialog="tofu-ceremony"]')
    ceremony = page.evaluate("""did => {
        const c = app._e2eActiveTofuCeremony;
        if (!c || c.deviceId !== did || !c.verifiedPubkeyRawB64) return null;
        return atob(c.verifiedPubkeyRawB64).length;
    }""", device_id)
    if ceremony not in (32, 97):
        raise RuntimeError("TOFU ceremony is missing the selected device's verified identity")
    leaf = "bootstrap-commit.p384" if ceremony == 97 else "bootstrap-commit"
    try:
        anchor = run_on_test_device(target, "cat", "--", f"{home}/{leaf}").strip()
    except RuntimeError:
        raise RuntimeError("cannot read the existing Bootstrap Commit on the test device") from None
    if not re.fullmatch(r"[0-9a-fA-F]{16}", anchor):
        raise RuntimeError("the test device Bootstrap Commit has an invalid format")
    commit = dialog.locator('#tofuRadioCommit')
    if fresh and not commit.is_visible():
        raise RuntimeError("first-trust E2E opened the wrong TOFU dialog")
    if commit.is_visible():
        commit.check()
    try:
        dialog.locator('#tofuCodeInput').fill(anchor)
        dialog.locator('#tofuContinueBtn, #tofuAcceptBtn').click()
    except Exception:
        raise RuntimeError("could not submit the Bootstrap Commit in omta") from None
    dialog.wait_for(state="hidden", timeout=15_000)
    page.wait_for_function("""did => {
        const host = app._knownHostsLoad()[did];
        return host?.verification === 'bootstrap' && host.fingerprint?.startsWith('SHA256:')
            && !!host.pubkey_raw_b64;
    }""", arg=device_id)
    print("Bootstrap Commit verified through the TOFU dialog")
