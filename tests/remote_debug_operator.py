#!/usr/bin/env python3
"""Connect to an authorized browser Remote Debug page and run allowlisted probes.

omts only sees the WebSocket code, public keys, packet sizes, and AES-GCM
ciphertexts. The command payload and result are encrypted between this script
and the browser page.
"""

from __future__ import annotations

import argparse
import asyncio
import base64
import contextlib
import json
import os
import struct
import sys
import tempfile
from typing import Any
from urllib.parse import urlparse

try:
    import fcntl
except ImportError:
    fcntl = None

import websockets
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.hazmat.primitives.kdf.hkdf import HKDF


WRITE_COMMANDS = frozenset({
    "sendTerminalText",
    "sendTerminalKey",
    "attachTerminal",
    "reconnectTerminal",
    "refreshTerminalSnapshot",
    "refitTerminal",
    "focusTerminal",
    "recoverTerminalSize",
})


def b64(data: bytes) -> str:
    return base64.b64encode(data).decode("ascii")


def unb64(text: str) -> bytes:
    return base64.b64decode(text.encode("ascii"))


def split_display_code(display_code: str) -> tuple[str, str, int]:
    """Split the displayed code into (relay_code, secret, node_id).

    Multi-node (#197 §7): the displayed code may end with an ``@n<id>``
    node tag — split it off FIRST (the tag sits after the SECRET, so a
    naive dash-split would mangle it). node_id 0 = no tag (single-node
    deployments keep emitting untagged codes).
    """
    code = display_code.strip()
    node_id = 0
    if "@" in code:
        head, _, tag = code.rpartition("@")
        if tag.startswith("n") and tag[1:].isdigit():
            node_id = int(tag[1:])
            code = head
        # a non-node '@' stays part of the code verbatim
    parts = code.split("-", 1)
    if len(parts) != 2 or not parts[0] or not parts[1]:
        raise ValueError("code must be the full RELAYCODE-SECRET value shown by the page")
    return parts[0], parts[1], node_id


def make_ws_url(base_url: str, relay_code: str, node_id: int = 0) -> str:
    parsed = urlparse(base_url)
    scheme = "wss" if parsed.scheme == "https" else "ws"
    prefix = parsed.path.rstrip("/")
    seg = f"/n{node_id}" if node_id else ""
    # The relay code rides the subprotocol, never the request line (issue
    # #16 W2-03): the request line lands in every access log.
    return f"{scheme}://{parsed.netloc}{prefix}{seg}/ws/remote-debug/operator"


def ws_protocols(relay_code: str) -> list:
    """The subprotocols the operator offers: the sentinel plus the code.

    Passed as ``subprotocols`` (not as a raw header): the library refuses a
    101 that settles on a subprotocol unless the client declared any.
    """
    return ["omt", f"omt-rd-operator.{relay_code}"]


@contextlib.contextmanager
def hold_operator_lock(relay_code: str):
    lock_name = f"omt-remote-debug-operator-{relay_code}.lock"
    lock_path = os.path.join(tempfile.gettempdir(), lock_name)
    with open(lock_path, "a+", encoding="utf-8") as lock_file:
        if fcntl is not None:
            try:
                fcntl.flock(lock_file.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as exc:
                raise RuntimeError(
                    "another remote_debug_operator.py process is already using this relay code on this host; "
                    "wait for it to exit before starting another command"
                ) from exc
        lock_file.seek(0)
        lock_file.truncate()
        lock_file.write(f"{os.getpid()}\n")
        lock_file.flush()
        try:
            yield
        finally:
            if fcntl is not None:
                fcntl.flock(lock_file.fileno(), fcntl.LOCK_UN)


def make_nonce(sender_id: int, seq: int) -> bytes:
    return struct.pack(">IQ", sender_id, seq)


class RemoteDebugCipher:
    def __init__(self, key: bytes, sender_id: int):
        self.aesgcm = AESGCM(key)
        self.sender_id = sender_id
        self.send_seq = 0
        self.last_recv_seq = 0

    def encrypt_json(self, value: Any) -> bytes:
        self.send_seq += 1
        plaintext = json.dumps(value, separators=(",", ":")).encode("utf-8")
        ciphertext = self.aesgcm.encrypt(make_nonce(self.sender_id, self.send_seq), plaintext, None)
        return json.dumps({
            "v": 1,
            "from": self.sender_id,
            "seq": self.send_seq,
            "ct": b64(ciphertext),
        }, separators=(",", ":")).encode("utf-8")

    def decrypt_json(self, wire: bytes) -> Any:
        envelope = json.loads(wire.decode("utf-8"))
        seq = int(envelope["seq"])
        if seq <= self.last_recv_seq:
            raise RuntimeError("remote debug replay rejected")
        plaintext = self.aesgcm.decrypt(make_nonce(int(envelope["from"]), seq), unb64(envelope["ct"]), None)
        self.last_recv_seq = seq
        return json.loads(plaintext.decode("utf-8"))


def derive_key(code: str, private_key: ec.EllipticCurvePrivateKey, page_pub: bytes, operator_pub: bytes) -> bytes:
    page_key = ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), page_pub)
    shared = private_key.exchange(ec.ECDH(), page_key)
    info = b"omt-remote-debug-v1" + page_pub + operator_pub
    return HKDF(
        algorithm=hashes.SHA256(),
        length=32,
        salt=code.encode("utf-8"),
        info=info,
    ).derive(shared)


async def recv_with_timeout(ws: Any, timeout: float, phase: str) -> bytes:
    try:
        data = await asyncio.wait_for(ws.recv(), timeout)
    except TimeoutError as exc:
        raise TimeoutError(
            f"timed out waiting for {phase} after {timeout:g}s; "
            "the browser page may still be connecting, disconnected, or on a different omts URL"
        ) from exc
    if isinstance(data, str):
        data = data.encode("utf-8")
    return data


async def run(args: argparse.Namespace) -> None:
    relay_code, auth_secret, node_id = split_display_code(args.code)
    with hold_operator_lock(relay_code):
        private_key = ec.generate_private_key(ec.SECP256R1())
        operator_pub = private_key.public_key().public_bytes(
            serialization.Encoding.X962,
            serialization.PublicFormat.UncompressedPoint,
        )
        url = make_ws_url(args.base_url, relay_code, node_id)
        timeout = max(1.0, float(args.timeout))
        async with websockets.connect(
            url,
            max_size=2**24,
            open_timeout=timeout,
            subprotocols=ws_protocols(relay_code),
        ) as ws:
            await ws.send(json.dumps({
                "kind": "hello",
                "role": "operator",
                "pub": b64(operator_pub),
            }, separators=(",", ":")).encode("utf-8"))
            first = await recv_with_timeout(ws, timeout, "page hello")
            hello = json.loads(first.decode("utf-8"))
            if hello.get("kind") != "hello" or hello.get("role") != "page":
                raise RuntimeError(f"unexpected page hello: {hello}")
            page_pub = unb64(hello["pub"])

            cipher = RemoteDebugCipher(derive_key(auth_secret, private_key, page_pub, operator_pub), sender_id=2)
            await ws.send(cipher.encrypt_json({"type": "operatorProof"}))
            ready_wire = await recv_with_timeout(ws, timeout, "encrypted page ready")
            ready = cipher.decrypt_json(ready_wire)
            if ready.get("type") != "ready":
                raise RuntimeError(f"unexpected ready payload: {ready}")

            capabilities = ready.get("capabilities")
            write_enabled = isinstance(capabilities, dict) and capabilities.get("write") is True
            command_args = json.loads(args.args_json) if args.args_json else {}
            if not isinstance(command_args, dict):
                raise ValueError("--args-json must decode to an object")
            command_needs_write = args.command in WRITE_COMMANDS or (
                args.command == "traceNextSnapshotReplay"
                and command_args.get("requestRefresh", True) is not False
            )
            if command_needs_write and not write_enabled:
                print(json.dumps({
                    "ok": False,
                    "error": {
                        "code": "write_not_authorized",
                        "message": "the page did not authorize Remote Debug write access; enable the checkbox and start a new session",
                        "command": args.command,
                    },
                    "capabilities": {"write": False},
                }, ensure_ascii=False, indent=2))
                return

            if args.session_id:
                command_args["sessionId"] = args.session_id
            await ws.send(cipher.encrypt_json({
                "id": "dump-1",
                "command": args.command,
                "args": command_args,
            }))
            result_wire = await recv_with_timeout(ws, timeout, "remote debug command result")
            result = cipher.decrypt_json(result_wire)
            print(json.dumps(result, ensure_ascii=False, indent=2))


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--base-url", required=True, help="Browser-facing omts base URL, including any path prefix")
    code = parser.add_mutually_exclusive_group(required=True)
    code.add_argument("--code", help="Full Remote Debug code shown in the app")
    code.add_argument("--code-stdin", action="store_true", help="Read one full authorization code from stdin")
    parser.add_argument("--session-id", default="", help="Optional terminal session id; defaults to current page session")
    parser.add_argument("--args-json", default="", help="Optional JSON object merged into command args")
    parser.add_argument("--timeout", type=float, default=60.0, help="Timeout in seconds for connect and each receive")
    parser.add_argument(
        "--command",
        default="dumpTerminalState",
        choices=[
            "dumpTerminalState",
            "dumpTerminalDiagnostics",
            "dumpXtermOperationHistory",
            "startTerminalInteractionTrace",
            "dumpTerminalInteractionTrace",
            "stopTerminalInteractionTrace",
            "traceNextSnapshotReplay",
            "dumpSnapshotReplayTrace",
            "exportSnapshotReplayFixture",
            "attachTerminal",
            "dumpPageConsole",
            "dumpReloadDiag",
            "sendTerminalText",
            "sendTerminalKey",
            "reconnectTerminal",
            "refreshTerminalSnapshot",
            "refitTerminal",
            "focusTerminal",
            "recoverTerminalSize",
            "ping",
        ],
    )
    args = parser.parse_args()
    if args.code_stdin:
        args.code = sys.stdin.readline().strip()
        if not args.code:
            parser.error("missing Remote Debug code on stdin")
    asyncio.run(run(args))


if __name__ == "__main__":
    main()
