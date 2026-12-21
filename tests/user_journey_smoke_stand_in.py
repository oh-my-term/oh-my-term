#!/usr/bin/env python3
"""A stand-in for the login endpoint, bound to 127.0.0.1 on a free port.

usage: user_journey_smoke_stand_in.py <scenario>

It prints the port it listens on, answers one HTTP request with the canned
response of the scenario, then exits (after a timeout if nobody connects).
Journey 5 of user_journey_smoke.sh is run against it by
user_journey_smoke_offline.sh, to see what the real curl hands to the parser.

SECRET marks a cookie value that must never reach a log; BODYSECRET one that
exists only in the body. Every scenario's body starts with a line that looks
exactly like a correct Set-Cookie header (so that reading the body as headers
would show); the truncated one is cut off just after that line.

  good        a correct Set-Cookie header
  body_only   no Set-Cookie header, the look-alike only in the body
  info_only   the informational reply (100) carries the cookie, the final
              response does not
  both        the informational reply carries a decoy cookie, the final
              response the right one
  trailer     correct headers, a chunked body (the look-alike line), then a
              trailer field whose value is a number (reading it as a status
              line would show)
  truncated   correct headers, but the body is cut off (curl exits 18)

With STAND_IN_EXIT set in the environment, the stand-in exits with that code
after it answered. The self-test uses it to check that such a run does not
count as a result.
"""
import os
import socket
import sys

scenario = sys.argv[1]
CRLF = b"\r\n"
# The body starts with a line that looks exactly like a correct Set-Cookie
# header, with every attribute Journey 5 asks for: a parser that read the body
# as if it were the response's headers would accept it. BODYSECRET marks that
# value.
BODY = (b'Set-Cookie: jwt_token=BODYSECRET; Path=/; HttpOnly; SameSite=Strict\n'
        b'{"token": "BODYTOKEN"}\n')
GOOD = b"Set-Cookie: jwt_token=SECRET; Path=/; HttpOnly; SameSite=Strict" + CRLF
INFO = b"HTTP/1.1 100 Continue" + CRLF
HEAD = b"HTTP/1.1 200 OK" + CRLF + b"Content-Type: application/json" + CRLF
LENGTH = b"Content-Length: %d" % len(BODY) + CRLF
CHUNK = b"%x" % len(BODY) + CRLF + BODY + CRLF

RESPONSES = {
    "good": HEAD + GOOD + LENGTH + CRLF + BODY,
    "body_only": HEAD + LENGTH + CRLF + BODY,
    "info_only": INFO + GOOD + CRLF + HEAD + LENGTH + CRLF + BODY,
    "both": INFO + GOOD.replace(b"SECRET", b"SECRET0") + CRLF + HEAD + GOOD + LENGTH + CRLF + BODY,
    "trailer": HEAD + GOOD + b"Transfer-Encoding: chunked" + CRLF + b"Trailer: X-Metric" + CRLF + CRLF
    + CHUNK + b"0" + CRLF + b"X-Metric: 12345" + CRLF + CRLF,
    "truncated": HEAD + GOOD + b"Content-Length: 400" + CRLF + CRLF + BODY[:70],
}
if scenario not in RESPONSES:
    sys.exit("unknown scenario: %s" % scenario)

listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
listener.bind(("127.0.0.1", 0))
listener.listen(1)
print(listener.getsockname()[1], flush=True)
listener.settimeout(10)
try:
    connection, _ = listener.accept()
except socket.timeout:
    sys.exit(0)
with connection:
    connection.settimeout(5)
    request = b""
    while b"\r\n\r\n" not in request:
        chunk = connection.recv(4096)
        if not chunk:
            break
        request += chunk
    head, _, rest = request.partition(b"\r\n\r\n")
    length = 0
    for line in head.split(b"\r\n")[1:]:
        name, _, value = line.partition(b":")
        if name.strip().lower() == b"content-length":
            length = int(value.strip() or 0)
    while len(rest) < length:
        chunk = connection.recv(4096)
        if not chunk:
            break
        rest += chunk
    connection.sendall(RESPONSES[scenario])
listener.close()
sys.exit(int(os.environ.get("STAND_IN_EXIT", "0")))
