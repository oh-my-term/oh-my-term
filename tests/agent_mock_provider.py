#!/usr/bin/env python3
"""Scriptable openai-compatible mock LLM server for the omt agent e2e lane.

Stdlib-only. Listens on 127.0.0.1:<port>, serves POST /v1/chat/completions as
an SSE stream. The response for a request is picked from a script JSON:

    {
      "steps": [
        {"tool_calls": [{"name": "session_create", "args": {...}}]},
        {"tool_calls": [{"name": "terminal_write", "args": {...}}]},
        {"content": "all done"}
      ]
    }

Step selection is STATELESS: the mock counts how many assistant messages the
request already carries (the harness sends full history) — that count indexes
the script. Steps beyond the script repeat the last entry. This keeps the
mock deterministic regardless of retries/reconnects.

Sentinel substitution: a literal "$SESSION" in a step's tool args is replaced
with the first session_id found in the request's own tool results (the
session_create result the harness echoes back). This lets later steps target
the session created by step 0 without any mock-side state or lane-side
script patching — the id is derived purely from the request.

Served same-origin behind the test-env nginx (deploy/nginx/test.conf.template
`agent-mock` location), so the browser page's CSP connect-src 'self' allows
the direct transport without any CORS relaxation. A title-generation request
is recognized by its dedicated system prompt and answered separately, with no
script-step advancement; GET /__status exposes request counters for the lane.
"""

import json
import os
import re
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Lock
from urllib.parse import urlsplit

SESSION_ID_RE = re.compile(r'"session_id"\s*:\s*"([^"]+)"')
TITLE_PROMPT = "Generate a short conversation title"
AUTO_TITLE = "E2E auto title"


def sse_chunk(payload):
    return f"data: {json.dumps(payload, ensure_ascii=False)}\n\n".encode("utf-8")


def find_session_id(messages):
    """First session_id in any tool-result content the request carries."""
    for m in messages:
        if m.get("role") != "tool":
            continue
        content = m.get("content")
        if not isinstance(content, str):
            continue
        found = SESSION_ID_RE.search(content)
        if found:
            return found.group(1)
    return None


def substitute(value, mapping):
    if isinstance(value, str):
        for key, repl in mapping.items():
            value = value.replace(key, repl)
        return value
    if isinstance(value, list):
        return [substitute(v, mapping) for v in value]
    if isinstance(value, dict):
        return {k: substitute(v, mapping) for k, v in value.items()}
    return value


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):  # quiet
        pass

    def _script(self):
        return self.server.script

    def _stats(self):
        with self.server.stats_lock:
            return dict(self.server.stats)

    def _json(self, payload):
        data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if urlsplit(self.path).path == "/__status":
            self._json(self._stats())
            return
        self.send_error(404)

    def do_POST(self):
        if not urlsplit(self.path).path.endswith("/chat/completions"):
            self.send_error(404)
            return
        length = int(self.headers.get("Content-Length") or 0)
        body = json.loads(self.rfile.read(length) or b"{}")
        messages = body.get("messages") or []
        title_request = any(
            m.get("role") == "system"
            and TITLE_PROMPT in str(m.get("content") or "")
            for m in messages
        )
        with self.server.stats_lock:
            if title_request:
                self.server.stats["title_requests"] += 1
                if body.get("tools"):
                    self.server.stats["title_with_tools"] += 1
                else:
                    self.server.stats["title_no_tools"] += 1
            else:
                self.server.stats["script_requests"] += 1

        if title_request:
            # Title generation is deliberately independent from the action
            # script. Returning here prevents this no-tools request from
            # consuming the next assistant-turn step (or creating a second
            # terminal session when it arrives with assistant_turns == 0).
            step = {"content": AUTO_TITLE}
            assistant_turns = 0
        else:
            assistant_turns = sum(
                1 for m in messages if m.get("role") == "assistant"
            )
            steps = self._script().get("steps") or []
            if not steps:
                self.send_error(500, "empty script")
                return
            step = steps[min(assistant_turns, len(steps) - 1)]
        mapping = {}
        session_id = find_session_id(messages)
        if session_id:
            mapping["$SESSION"] = session_id
        if step.get("tool_calls"):
            step = dict(step, tool_calls=[
                dict(call, args=substitute(call.get("args") or {}, mapping))
                for call in step["tool_calls"]
            ])

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()

        def write_chunk(data):
            self.wfile.write(("%x\r\n" % len(data)).encode() + data + b"\r\n")
            self.wfile.flush()

        if step.get("content"):
            write_chunk(sse_chunk({
                "id": "mock", "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": {"role": "assistant", "content": step["content"]}, "finish_reason": None}],
            }))
        for i, call in enumerate(step.get("tool_calls") or []):
            write_chunk(sse_chunk({
                "id": "mock", "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": {"tool_calls": [{
                    "index": i,
                    "id": f"call_{assistant_turns}_{i}",
                    "type": "function",
                    "function": {"name": call["name"], "arguments": json.dumps(call.get("args") or {})},
                }]}, "finish_reason": None}],
            }))
        finish = "tool_calls" if step.get("tool_calls") else "stop"
        write_chunk(sse_chunk({
            "id": "mock", "object": "chat.completion.chunk",
            "choices": [{"index": 0, "delta": {}, "finish_reason": finish}],
        }))
        write_chunk(sse_chunk({
            "id": "mock", "object": "chat.completion.chunk",
            "choices": [{"index": 0, "delta": {}}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 10},
        }))
        write_chunk(b"data: [DONE]\n\n")
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8787
    script_path = sys.argv[2] if len(sys.argv) > 2 else "agent_mock_script.json"
    with open(script_path, "r", encoding="utf-8") as f:
        script = json.load(f)
    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    server.script = script
    server.stats_lock = Lock()
    server.stats = {
        "pid": os.getpid(),
        "script_requests": 0,
        "title_requests": 0,
        "title_no_tools": 0,
        "title_with_tools": 0,
    }
    server.serve_forever()


if __name__ == "__main__":
    main()
