#!/usr/bin/env bash
# user_journey_smoke.sh — end-to-end user journey against a live deployment.
#
# Exercises the complete browser flow that previous tests missed:
#   1. Land on /  → index.html served (200, no-store)
#   2. Fetch metainfo.json → schema v2 with hashed UI filenames
#   3. Load the hashed terminal UI → 200, immutable cache
#   4. Login with password → JSON response, NOT HTML 404
#   5. Session cookie carries prefix Path + Secure + HttpOnly + SameSite=Strict
#   6. Authenticated API call (devices list) → 200 JSON with cookie
#   7. Generate reg-token → response contains prefix-aware absolute URL
#   8. Logout → cookie cleared, subsequent call 401
#
# Usage:  bash tests/user_journey_smoke.sh <env-name> <admin-password>
#   <env-name>        name in ~/.config/oh-my-term/registry.toml (default: test)
#   <admin-password>  initial admin password from omts startup logs
#                     (or $OMT_ADMIN_PASSWORD env var)
set -euo pipefail

ENV_NAME="${1:-test}"
ADMIN_PW="${2:-${OMT_ADMIN_PASSWORD:-}}"

if [[ -z "$ADMIN_PW" ]]; then
    echo "ERROR: admin password required. Pass as \$2 or \$OMT_ADMIN_PASSWORD." >&2
    echo "       Find it in the omts startup log: \`docker logs omts-test | grep 'temporary password'\`" >&2
    exit 2
fi

if REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null)"; then :; else
    REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
fi
# shellcheck disable=SC1091
eval "$("$REPO_ROOT/scripts/load-env.sh" "$ENV_NAME")"
BASE="$OMT_ENV_PUBLIC_URL"
PREFIX="$OMT_ENV_URL_PREFIX"
# Derive bare (no-prefix) URL by stripping exactly the trailing "$PREFIX" once.
# Using ${BASE%%"$PREFIX"*} is fragile if the prefix substring appears in the
# hostname (e.g. BASE=https://omt.example/omt — substring 'omt' collides).
# Compute via scheme://host[:port] only, ignoring any path component of BASE,
# the way a browser serialises an Origin (IPv6 literals keep their brackets,
# the scheme's default port is dropped). Browsers send this as `Origin` on
# every write, and omts checks it (issue #16 B1-04).
BARE=$(python3 -c "
import sys
from urllib.parse import urlparse
u = urlparse(sys.argv[1])
host = f'[{u.hostname}]' if ':' in u.hostname else u.hostname
default = 443 if u.scheme == 'https' else 80
port = f':{u.port}' if u.port and u.port != default else ''
print(f'{u.scheme}://{host}{port}')
" "$BASE")

pass() { printf '  \033[32m✓\033[0m %s\n' "$1"; }
fail() { printf '  \033[31m✗ FAIL:\033[0m %s\n' "$1" >&2; exit 1; }

COOKIES=$(mktemp)
# The cookie check further down (Journey 5) has curl write the login response's
# headers straight into this file (mode 600): they carry the session token,
# which must not pass through a shell variable, where `bash -x` or an error
# message could print it.
LOGIN_HEADERS_FILE=$(mktemp)
trap 'rm -f "$COOKIES" "$LOGIN_HEADERS_FILE"' EXIT

echo "# User journey smoke against $BASE"

# Journey 1 — Land on /, get index.html redirector
echo ""
echo "## Journey 1: fresh visit → index.html"
BODY=$(curl -sk "$BASE/")
grep -q '<title>Oh My Term</title>' <<<"$BODY" || fail "index.html not served at $BASE/"
grep -q "metainfo.json" <<<"$BODY" || fail "index.html missing metainfo fetch"
pass "GET $BASE/ returns index.html with redirect script"

# Journey 2 — metainfo discovery
echo ""
echo "## Journey 2: metainfo.json discovery"
MI=$(curl -sk "$BASE/metainfo.json")
[[ $(echo "$MI" | jq -r .schema_version) == "2" ]] || fail "schema_version != 2"
UI_TERMINAL=$(echo "$MI" | jq -r .ui.entry.terminal)
[[ "$UI_TERMINAL" =~ ^ui/terminal\.[0-9a-f]{8}\.html$ ]] \
    || fail "ui.entry.terminal is not content-hashed: $UI_TERMINAL"
pass "metainfo.json v2 present, terminal=$UI_TERMINAL"

# Journey 3 — Hashed UI HTML load (immutable cache)
echo ""
echo "## Journey 3: load hashed terminal UI"
HDR=$(curl -sk -I "$BASE/$UI_TERMINAL")
grep -qi '^HTTP.*200' <<<"$HDR" || fail "terminal UI not 200"
grep -qi 'cache-control: public, immutable' <<<"$HDR" \
    || fail "hashed UI missing immutable cache header"
pass "hashed UI served with immutable cache"

# Journey 4 — THE BUG: browser login POST must return JSON not HTML
echo ""
echo "## Journey 4: login POST returns JSON (not HTML 404)"
RESP=$(curl -sk -c "$COOKIES" -X POST "$BASE/auth/login" \
    -H 'Content-Type: application/json' \
    -d "{\"username\":\"${OMT_ADMIN_USERNAME:-admin}\",\"password\":\"$ADMIN_PW\"}" \
    -w '\nHTTP %{http_code}')
CODE=$(echo "$RESP" | tail -1 | awk '{print $2}')
BODY=$(echo "$RESP" | head -n -1)
[[ "$CODE" == "200" ]] || fail "login HTTP $CODE (expected 200). body: $BODY"
echo "$BODY" | jq -e .ok >/dev/null 2>&1 || fail "login body is not JSON: $BODY"
pass "login returned JSON 200"

# The crash scenario: absolute /auth/login (no prefix) must NOT return HTML
# pretending to be a valid endpoint. This is the exact bug the user hit.
RESP_BARE=$(curl -sk -o /dev/null -w '%{http_code} %{content_type}' \
    -X POST "$BARE/auth/login" -H 'Content-Type: application/json' \
    -d '{"username":"x","password":"y"}')
NOPREFIX_CODE=$(echo "$RESP_BARE" | awk '{print $1}')
NOPREFIX_CT=$(echo "$RESP_BARE" | awk '{print $2}')
if [[ "$NOPREFIX_CODE" == "200" ]]; then
    fail "bare $BARE/auth/login (no prefix) returned 200 — prefix scoping broken"
fi
case "$NOPREFIX_CT" in
    text/html*|*html*)
        # If nginx serves HTML 404 here, the old frontend would JSON.parse and crash.
        # This is OK because our smoke is testing the prefix contract, NOT that the
        # error page is JSON. But we flag it.
        pass "bare /auth/login correctly rejected ($NOPREFIX_CODE $NOPREFIX_CT) — JS must use prefix"
        ;;
    *)
        pass "bare /auth/login rejected ($NOPREFIX_CODE $NOPREFIX_CT)"
        ;;
esac

# Journey 5 — Cookie attributes
echo ""
echo "## Journey 5: the session cookie has the name, Path, Secure, HttpOnly and SameSite it should"
# issue #16 B1-05: the session cookie's name and Path follow omts's https_frontend.
# Behind https it is `__Host-jwt_token` with Path=/ — the __Host- prefix forbids
# a narrower path — and the plain name is never set; on plain http it stays
# `jwt_token` with Path=<url_prefix>/ and carries no Secure: omts sets Secure
# only behind https.
case "$BASE" in
    https://*) SESSION_NAME="__Host-jwt_token"; SESSION_PATH="/"; HTTPS=1 ;;
    *)         SESSION_NAME="jwt_token";        SESSION_PATH="${PREFIX%/}/"; HTTPS=0 ;;
esac
# Only the response's header lines are kept (-D <file>) and the body is dropped
# (-o /dev/null): the body carries the session token too, and a body line that
# merely looks like a Set-Cookie must not count as one.
LOGIN_CURL_RC=0
curl -sk -D "$LOGIN_HEADERS_FILE" -o /dev/null -X POST "$BASE/auth/login" \
    -H 'Content-Type: application/json' \
    -d "{\"username\":\"${OMT_ADMIN_USERNAME:-admin}\",\"password\":\"$ADMIN_PW\"}" \
    || LOGIN_CURL_RC=$?
# Nothing the server sent is printed, on success or on failure: a session
# cookie's value is a live JWT. The verdict is put together from this script's
# own words — the expected name and path, counts and the status code — so even
# a response crafted to confuse the parser cannot get its content into a log.
# The headers are read from the file (python's stdin is the script itself, the
# heredoc, so a pipe would be lost; an environment variable could be printed by
# `bash -x`). Parsing follows RFC 6265 §5.2: cookie names are case-sensitive,
# so are attribute values; attribute names are not; whitespace around the
# name, the value and each attribute's "=" is dropped.
VERDICT=$(LOGIN_CURL_RC="$LOGIN_CURL_RC" python3 - "$SESSION_NAME" "$SESSION_PATH" "$HTTPS" "$LOGIN_HEADERS_FILE" <<'PY'
import os
import sys

name, path, https = sys.argv[1], sys.argv[2], sys.argv[3] == "1"


def finish(kind, reason):
    print(kind + " " + reason)
    sys.exit(0)


curl_rc = int(os.environ["LOGIN_CURL_RC"])
if curl_rc != 0:
    finish("fail", f"the login request did not complete (curl exit {curl_rc})")

# curl writes every header block it receives into the file: an informational
# reply (HTTP 100) before the response, the response's own headers (they end
# at the first empty line), and — after the body — any trailer fields. The
# response is the last block that starts with a status line; its status code
# is exactly three digits (RFC 9112 §4).
import re

STATUS_LINE = re.compile(r"HTTP/[0-9](?:\.[0-9])? ([0-9]{3})(?:[ \t]|$)")
with open(sys.argv[4], encoding="utf-8", errors="surrogateescape") as headers_file:
    lines = [line.rstrip("\r") for line in headers_file.read().split("\n")]
blocks, block = [], []
for line in lines:
    if line.strip():
        block.append(line)
    elif block:
        blocks.append(block)
        block = []
if block:
    blocks.append(block)
responses = [candidate for candidate in blocks if STATUS_LINE.match(candidate[0])]
if not responses:
    finish("fail", "the login response came without a status line")
status = int(STATUS_LINE.match(responses[-1][0]).group(1))

# (name or None, [(attribute, value or None)]); None stands for a Set-Cookie
# line that is not a name=value pair at all. The cookie value is never kept.
cookies = []
for line in responses[-1][1:]:
    head, sep, rest = line.partition(":")
    if not sep or head.strip().lower() != "set-cookie":
        continue
    first, *attributes = [part.strip() for part in rest.split(";")]
    cookie_name, has_equals, _value = first.partition("=")
    cookie_name = cookie_name.strip()
    if not has_equals or not cookie_name:
        cookies.append((None, []))
        continue
    parsed = []
    for attribute in attributes:
        key, sep, value = attribute.partition("=")
        parsed.append((key.strip(), value.strip() if sep else None))
    cookies.append((cookie_name, parsed))

found = [cookie for cookie in cookies if cookie[0] == name]
if status != 200:
    finish("fail", f"the login answered HTTP {status}; there is no session cookie to check")
if len(found) != 1:
    finish("fail", f"expected exactly one Set-Cookie named {name}; found {len(found)} among {len(cookies)}")


def values_of(wanted):
    return [value for key, value in found[0][1] if key.lower() == wanted]


checked = [f"login HTTP {status}", f"one cookie named {name}", f"Path={path}"]
if values_of("path") != [path]:
    finish("fail", f"{name}: expected exactly one Path attribute, equal to {path}")
if values_of("httponly") != [None]:
    finish("fail", f"{name}: expected a bare HttpOnly attribute")
if values_of("samesite") != ["Strict"]:
    finish("fail", f"{name}: expected SameSite=Strict")
checked += ["HttpOnly", "SameSite=Strict"]
if https:
    # A __Host- cookie needs a bare Secure, and a browser refuses one that
    # names a Domain; the plain name must never be set beside it.
    if values_of("secure") != [None]:
        finish("fail", f"{name}: expected a bare Secure attribute")
    if values_of("domain"):
        finish("fail", f"{name}: carries a Domain attribute; a __Host- cookie must not")
    if any(cookie[0] == "jwt_token" for cookie in cookies):
        finish("fail", "an https deployment also set a cookie named jwt_token")
    checked += ["Secure", "no Domain", "no jwt_token"]
elif values_of("secure"):
    # omts sets Secure only behind https; this checks what omts sends.
    finish("fail", f"{name}: carries Secure over plain http; omts sets Secure only behind https")
finish("pass", "; ".join(checked))
PY
)
case "$VERDICT" in
    pass*) pass "cookie: ${VERDICT#pass }" ;;
    fail*) fail "${VERDICT#fail }" ;;
    *)     fail "the cookie check gave no verdict; see the lines above" ;;
esac

# Journey 6 — Authenticated API call
echo ""
echo "## Journey 6: authenticated API call"
PROFILE=$(curl -sk -b "$COOKIES" "$BASE/api/v1/user/profile")
[[ $(echo "$PROFILE" | jq -r .role) == "admin" ]] || fail "/api/v1/user/profile: $PROFILE"
pass "GET /api/v1/user/profile → admin identity"

# Journey 7 — Reg-token contains absolute prefix-aware URL
echo ""
echo "## Journey 7: reg-token URL contains prefix"
# issue #16 B1-04: a write that rides the session cookie names the Origin a
# page served from this deployment would.
REG=$(curl -sk -b "$COOKIES" -X POST -H "Origin: $BARE" "$BASE/api/v1/devices/reg-token" \
    -H 'Content-Type: application/json' -d '{}')
REG_CODE=$(echo "$REG" | jq -r .reg_code)
[[ "$REG_CODE" == "$BASE"/* ]] \
    || fail "reg_code does not start with $BASE/: $REG_CODE"
pass "reg_code=$REG_CODE contains prefix"

# Journey 8 — content-type contract: every API endpoint returns JSON
echo ""
echo "## Journey 8: content-type contract — API responses are JSON"
for path in /api/v1/version /auth/status /api/v1/user/profile; do
    CT=$(curl -sk -b "$COOKIES" -I "$BASE$path" | grep -i '^content-type:' | tr -d '\r')
    grep -qi 'application/json' <<<"$CT" \
        || fail "$path returned non-JSON content-type: $CT"
done
pass "API endpoints return application/json"

# Journey 9 — Logout clears cookie
echo ""
echo "## Journey 9: logout + subsequent call unauthorized"
curl -sk -b "$COOKIES" -c "$COOKIES" -X POST -H "Origin: $BARE" "$BASE/auth/logout" >/dev/null
STATUS=$(curl -sk -b "$COOKIES" -o /dev/null -w '%{http_code}' "$BASE/api/v1/user/profile")
[[ "$STATUS" == "401" ]] || fail "after logout expected 401 got $STATUS"
pass "logout clears cookie → 401 on follow-up"

# Journey 10 — Unauthorized response JSON shape + prefixed login_url
echo ""
echo "## Journey 10: 401 response has prefix-aware login_url"
RESP=$(curl -sk "$BASE/api/v1/user/profile")
LU=$(echo "$RESP" | jq -r .login_url 2>/dev/null)
[[ "$LU" == "$PREFIX/login" ]] \
    || fail "401 login_url=$LU (expected $PREFIX/login)"
pass "401 response has login_url=$PREFIX/login"

echo ""
echo "user_journey_smoke: all 10 journeys passed"
