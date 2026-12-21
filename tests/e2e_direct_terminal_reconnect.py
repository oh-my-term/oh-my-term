#!/usr/bin/env python3
"""用 Chromium 和隔离容器验证 omta 直连恢复及加密收帧。"""

import argparse
import asyncio
import json
import os
import re
import ssl
import subprocess
import tempfile
from base64 import b64encode
from contextlib import contextmanager
from http import HTTPStatus
from pathlib import Path
from uuid import uuid4

from playwright.async_api import async_playwright
from websockets.asyncio.client import connect
from websockets.asyncio.server import serve
from websockets.exceptions import ConnectionClosed

from isolated_omtc import isolated_omtc


def docker(*args, merge_stderr=False, **kwargs):
    return subprocess.run(
        ["docker", *args], check=True, stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT if merge_stderr else subprocess.PIPE, text=True, timeout=20, **kwargs,
    ).stdout.strip()


@contextmanager
def isolated_device(binary, image):
    network = f"omt-terminal-reconnect-{uuid4().hex}"
    docker("network", "create", "--internal", network)
    container = None
    try:
        container = docker(
            "run", "-d", "--pull=never", "--network", network, "--read-only",
            "--user", "1001:1001", "--cap-drop=ALL", "--security-opt", "no-new-privileges",
            "--tmpfs", "/tmp:rw,exec,nosuid,nodev,mode=1777,size=100m",
            "--mount", f"type=bind,source={binary},target=/usr/local/bin/omtc,readonly",
            "-e", "HOME=/tmp/omt", "-e", "USER=lab", "-e", "LOGNAME=lab",
            "-e", "SHELL=/bin/bash", "-e", "OMT_DISABLE_DEFAULT_DERP=1",
            "--entrypoint", "/bin/bash", image, "-ec",
            'umask 077; mkdir -p "$HOME/.ssh" "$HOME/.omt"; cd "$HOME"; '
            "exec omtc start --direct --listen 0.0.0.0:4222",
        )
        yield container
    finally:
        if container:
            docker("rm", "-f", container)
        docker("network", "rm", network)


async def read_device(container):
    async with asyncio.timeout(15):
        while True:
            log = docker("logs", container, merge_stderr=True)
            fingerprint = re.search(r"Identity SHA256: (SHA256:\S+)", log)
            if fingerprint and "Direct mode listening on 0.0.0.0:4222" in log:
                address = docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", container)
                return fingerprint[1], f"ws://{address}:4222/ws/device"
            running, code = docker("inspect", "-f", "{{.State.Running}} {{.State.ExitCode}}", container).split()
            if running != "true":
                raise RuntimeError(f"隔离设备启动失败，退出码 {code}")
            await asyncio.sleep(0.1)


def tls_context(directory):
    cert = Path(directory) / "cert.pem"
    key = Path(directory) / "key.pem"
    subprocess.run(
        ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
         "-subj", "/CN=localhost", "-keyout", str(key), "-out", str(cert)],
        check=True, capture_output=True, timeout=15,
    )
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, key)
    return context


async def forward(source, target, outbound=None):
    try:
        async for message in source:
            if outbound is not None and isinstance(message, bytes):
                outbound.append(message)
            await target.send(message)
    except ConnectionClosed:
        pass


async def wait_output(page, session, marker):
    await page.wait_for_function("""({ session, marker }) => {
        const buffer = app.terminals[session]?.term?.buffer.active;
        if (!buffer) return false;
        for (let i = 0; i < buffer.length; i++) {
            if (buffer.getLine(i)?.translateToString(true).trim() === marker) return true;
        }
        return false;
    }""", arg={"session": session, "marker": marker})


async def send_input(page, session, command):
    assert await page.evaluate("""({ session, command }) =>
        app._sendInput(session, command + '\\r', app.terminals[session].ws)
    """, {"session": session, "command": command}), "终端未接受输入"


async def create_terminal(page):
    await page.locator("#newSessionBtn").click()
    await page.locator("#newSessionModal").wait_for()
    await page.locator('#newSessionModal [data-session-kind="terminal"]').click()
    await page.locator("#newConnectionList .conn-item").first.click()
    await page.locator("#newName").fill("reconnect-pty")
    await page.locator("[data-new-session-create]").click()
    await page.locator("#newSessionModal").wait_for(state="hidden")
    session = await page.wait_for_function("""() => {
        const row = app.sessions.find(item => item.name === 'reconnect-pty');
        return app.terminals[row?.id]?.e2eReady && row.id;
    }""")
    return await session.json_value()


async def verify_auth_recovery(page, session, outbound):
    assert await page.evaluate("""async id => {
        const entry = app.terminals[id];
        const cryptoSession = app._e2e[id];
        window.beforeAuthRecovery = { entry, cryptoSession, token: cryptoSession.reconnectToken };
        app._showIdentityMissingOverlay(id);
        const overlay = document.getElementById('disconnectedOverlay');
        if (overlay.dataset.mode !== 'identity-missing' || overlay.style.display === 'none'
            || !Object.hasOwn(entry, 'e2eRejectMsg') || !entry.e2eRejectMode) {
            throw new Error('未显示待恢复的连接密钥弹层');
        }
        return app._e2eTryReconnect(id, entry.ws);
    }""", session), "未发送 REKEY"
    await page.wait_for_function("""id => {
        const { entry, cryptoSession, token } = beforeAuthRecovery;
        return app.terminals[id] === entry && app._e2e[id] === cryptoSession
            && cryptoSession.reconnectToken !== token && entry.e2eReady
            && !Object.hasOwn(entry, 'e2eRejectMsg') && !Object.hasOwn(entry, 'e2eRejectMode');
    }""", arg=session)
    overlay = page.locator("#disconnectedOverlay")
    await overlay.wait_for(state="hidden")

    outbound.clear()
    assert await page.evaluate("""async id => {
        const { entry, cryptoSession } = beforeAuthRecovery;
        beforeAuthRecovery.watermark = cryptoSession.receive.lastSeen.get(0);
        if (cryptoSession.sendSeq <= 0 || beforeAuthRecovery.watermark === undefined) {
            throw new Error('完整重认证前缺少已发送或已接收帧');
        }
        app._e2eReject(id, '测试重新认证');
        const overlay = document.getElementById('disconnectedOverlay');
        if (overlay.dataset.mode !== 'e2e-failed' || overlay.style.display === 'none'
            || !entry.e2eRejectMsg || !entry.e2eRejectMode) {
            throw new Error('未显示待恢复的认证失败弹层');
        }
        return app._e2eStartAuth(id, entry.ws);
    }""", session), "未发送完整 AUTH"
    await page.wait_for_function("""id => {
        const { entry, cryptoSession, watermark } = beforeAuthRecovery;
        const current = app._e2e[id];
        return app.terminals[id] === entry && entry.e2eReady && current?.currentKey
            && current.transportKey !== cryptoSession.transportKey && current.receive === cryptoSession.receive
            && current.receive.lastSeen.get(0) >= watermark
            && !Object.hasOwn(entry, 'e2eRejectMsg') && !Object.hasOwn(entry, 'e2eRejectMode');
    }""", arg=session)
    await overlay.wait_for(state="hidden")
    await send_input(page, session, "printf 'written-after-full-auth\\n'")
    await wait_output(page, session, "written-after-full-auth")
    first_seq = await page.evaluate("""({ id, frames }) => {
        const sid = app._wireSessionId(id);
        const senderId = app._e2e[id].senderId;
        for (const frame of frames) {
            const { header } = app._decodeFrame(Uint8Array.from(atob(frame), c => c.charCodeAt(0)));
            if (header.sid === sid && header.kv > 0 && header.senderId === senderId) return Number(header.seq);
        }
        return null;
    }""", {"id": session, "frames": [b64encode(frame).decode("ascii") for frame in outbound]})
    assert first_seq == 0, f"完整重认证的首个加密发送序号为 {first_seq}"


async def verify(page, container, profile, gate, viewers, origin, outbound):
    # Simulate the main window and its persistent test identity across reloads.
    await page.add_init_script("""window.__TAURI_INTERNALS__ = {invoke: async () => null};
        window.__OMT_NORMAL_WINDOW__ = 'main';
        document.addEventListener('DOMContentLoaded', () => {
            if (localStorage.getItem('omt_identity')) window.app?._loadIdentity();
        });""")
    await page.add_init_script("window.__OMT_SHELL__ = " + json.dumps({
        "contract_version": 1, "platform": "linux", "local_assets": True, "profile": profile,
    }))

    async def local_requests(route):
        if route.request.url.startswith(origin + "/"):
            await route.continue_()
        else:
            await route.abort()

    await page.route("**/*", local_requests)
    await page.goto(origin + "/terminal.html", wait_until="domcontentloaded")
    await page.wait_for_function("window.app?._startupAuthReady")
    key = await page.evaluate("""async () => {
        await app._createIdentity('terminal-reconnect', null, 'ed25519');
        return app._identity.publicKey;
    }""")
    assert key.startswith("ssh-ed25519 ")
    docker("exec", "-i", container, "/bin/bash", "-ec",
           'umask 077; cat > "$HOME/.ssh/authorized_keys"', input=key + "\n")
    await page.evaluate("""async device => {
        await app.fetchDevices(false);
        await app.fetchSessions();
        await app._requestDeviceCatalog(app._deviceViewerTarget(device));
        await app._renameDeviceOnOmtc(device, 'Reconnect test device');
        await app.fetchDevices(false);
        await app.fetchSessions();
    }""", profile["direct"]["device_id"])
    session = await create_terminal(page)
    await send_input(page, session,
                     "stty -echo; for i in {1..72}; do printf 'before-%s\\n' \"$i\"; sleep 0.025; done; "
                     "printf 'ready-for-cut\\n'; while [ ! -f /tmp/reconnect-release ]; do sleep 0.05; done; "
                     "printf 'written-during-disconnect\\n'; touch /tmp/reconnect-written")
    await wait_output(page, session, "ready-for-cut")
    await page.evaluate("""id => {
        const entry = app.terminals[id];
        window.beforeReconnect = { entry, ws: entry.ws };
    }""", session)

    gate.clear()
    try:
        assert len(viewers) == 1, "设备目录和 PTY 应复用一条 WebSocket"
        for viewer in tuple(viewers):
            viewer.transport.abort()
        await page.wait_for_function("id => app.terminals[id]?.ws !== beforeReconnect.ws", arg=session)
        docker("exec", container, "touch", "/tmp/reconnect-release")
        async with asyncio.timeout(5):
            while docker("exec", container, "sh", "-c",
                         "test ! -f /tmp/reconnect-written || echo written") != "written":
                await asyncio.sleep(0.05)
    finally:
        gate.set()

    await page.wait_for_function("""id => {
        const entry = app.terminals[id];
        return entry === beforeReconnect.entry && entry.e2eReady && entry.ws?.readyState === 1;
    }""", arg=session)
    await wait_output(page, session, "written-during-disconnect")
    await send_input(page, session, "printf 'written-after-reconnect\\n'")
    await wait_output(page, session, "written-after-reconnect")
    await verify_auth_recovery(page, session, outbound)
    await send_input(page, session, "restore_pid=$$; echo saved-shell")
    await wait_output(page, session, "saved-shell")
    await page.evaluate("""id => {
        app.contextSessionId = id;
        app.detachSession();
        const row = app.sessions.find(s => s.id === id);
        row._cachedAt = Date.now();
        app._deviceCatalogBackoff = new Map([[row.device_id, { nextAt: Date.now() + 60000 }]]);
        app.connectTerminal(id);
    }""", session)
    for action in ("reattached", "reloaded"):
        if action == "reloaded":
            await page.reload(wait_until="domcontentloaded")
        await page.wait_for_function("""id => app.currentSessionId === id &&
            app.terminals[id]?.e2eReady && !app.terminals[id].snapshotPreview &&
            !app.terminals[id].el.querySelector('.catalog-notice')""", arg=session)
        await wait_output(page, session, "saved-shell")
        await send_input(page, session, f'test "$restore_pid" = "$$" && echo {action}')
        await wait_output(page, session, action)
        print(action, "same shell and restored screen")


async def run(binary, image, static, tls):
    html = (static / "terminal.html").read_text()

    def respond(connection, request):
        if request.path in ("/ws/device", "/receive"):
            return None
        if request.path != "/terminal.html":
            return connection.respond(HTTPStatus.NOT_FOUND, "")
        response = connection.respond(HTTPStatus.OK, html)
        del response.headers["Content-Type"]
        response.headers["Content-Type"] = "text/html; charset=utf-8"
        return response

    gate = asyncio.Event()
    gate.set()
    viewers = set()
    outbound = []
    with isolated_device(binary, image) as container:
        fingerprint, upstream = await read_device(container)

        async def relay(viewer):
            if viewer.request.path == "/receive":
                await forward(viewer, viewer)
                return
            await gate.wait()
            viewers.add(viewer)
            try:
                async with connect(upstream, proxy=None, max_size=None) as device:
                    tasks = [
                        asyncio.create_task(forward(viewer, device, outbound)),
                        asyncio.create_task(forward(device, viewer)),
                    ]
                    done, pending = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
                    for task in pending:
                        task.cancel()
                    await asyncio.gather(*pending, return_exceptions=True)
                    await asyncio.gather(*done)
            finally:
                viewers.discard(viewer)

        async with serve(relay, "127.0.0.1", 0, ssl=tls, process_request=respond, max_size=None) as server:
            port = server.sockets[0].getsockname()[1]
            profile = {"id": "local", "name": "Reconnect test", "direct": {
                "device_id": fingerprint.removeprefix("SHA256:").replace("+", "-").replace("/", "_"),
                "ws_url": f"wss://127.0.0.1:{port}/ws/device", "fingerprint": fingerprint,
            }}
            async with async_playwright() as playwright:
                browser = await playwright.chromium.launch(executable_path=os.getenv("CHROMIUM_BIN"))
                try:
                    page = await browser.new_page(ignore_https_errors=True, locale="en-US")
                    page.set_default_timeout(15000)
                    await verify(page, container, profile, gate, viewers, f"https://127.0.0.1:{port}", outbound)
                    async with asyncio.timeout(15):
                        await page.evaluate(Path(__file__).with_name("e2e_terminal_receive.js").read_text())
                finally:
                    await browser.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("omtc", nargs="?", type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument("--image", default="nginx:1.31.9")
    parser.add_argument("--static", type=Path, default=Path(__file__).resolve().parents[1] / "web/static")
    args = parser.parse_args()
    with isolated_omtc(args.omtc) as binary, tempfile.TemporaryDirectory(prefix="omt-terminal-reconnect-") as directory:
        asyncio.run(run(binary, args.image, args.static, tls_context(directory)))
    print("通过：直连恢复 PTY 输出，REKEY 和完整 AUTH 清理拒绝弹层，加密收帧按密钥及连接提交")


if __name__ == "__main__":
    main()
