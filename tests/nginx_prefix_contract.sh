#!/usr/bin/env bash
# Nginx URL-prefix contract smoke test.
#
# Requires a LIVE deployment at $OMT_ENV_PUBLIC_URL (env selected by first
# arg; defaults to `test`). Run after `/deploy <env>` has completed.
#
# Assertions:
#   1. GET <prefix>/api/v1/version → 200
#   2. GET /api/v1/version (bare, no prefix) → 404 / 301 / 302 (nginx strips)
#   3. Cache-Control: no-store on index.html + metainfo.json
#   4. Cache-Control: immutable on ui/*
#   5. Content-Security-Policy present on index.html
#   6. CORS does NOT echo an attacker origin
#   7. X-Content-Type-Options / X-Frame-Options / Referrer-Policy present
set -euo pipefail

ENV_NAME="${1:-test}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=/dev/null
eval "$("$REPO_ROOT/scripts/load-env.sh" "$ENV_NAME")"

BASE="$OMT_ENV_PUBLIC_URL"
PREFIX="$OMT_ENV_URL_PREFIX"

echo "## nginx prefix contract against $BASE (prefix=$PREFIX)"

fail() { echo "FAIL: $*" >&2; exit 1; }

echo "# 1. Prefixed API reachable"
CODE=$(curl -sk -o /dev/null -w '%{http_code}' "$BASE/api/v1/version")
[[ "$CODE" == "200" ]] || fail "$BASE/api/v1/version -> $CODE (expected 200)"

echo "# 2. Bare API (no prefix) must NOT leak through"
BARE_BASE="${BASE%%$PREFIX*}"
if [[ "$BARE_BASE" != "$BASE" ]]; then
    CODE=$(curl -sk -o /dev/null -w '%{http_code}' "$BARE_BASE/api/v1/version")
    case "$CODE" in
        404|301|302) ;;  # expected: not served without prefix
        200) fail "$BARE_BASE/api/v1/version returned 200 — prefix stripping is leaky" ;;
        *) echo "  note: bare API returned $CODE (accepting as non-200)" ;;
    esac
fi

# Helper to read a response header. Uses `curl -sI` + awk — tolerates CRLF.
hdr() {
    local url="$1"; local key="$2"; shift 2
    # Drain all headers: early awk exit can SIGPIPE curl/tr under pipefail
    # when the CSP header exceeds the pipe buffer. Print only the first match.
    curl -sk -I "$@" "$url" | tr -d '\r' \
        | awk -F': ' -v k="$key" '!seen && tolower($1) == tolower(k) {seen=1; $1=""; sub(/^ /,""); print}'
}

echo "# 3a. index.html Cache-Control: no-store"
H=$(hdr "$BASE/" "Cache-Control")
[[ "$H" == no-store* ]] || fail "index.html Cache-Control=\"$H\" (expected no-store)"

echo "# 3b. metainfo.json Cache-Control: no-store"
H=$(hdr "$BASE/metainfo.json" "Cache-Control")
[[ "$H" == no-store* ]] || fail "metainfo.json Cache-Control=\"$H\" (expected no-store)"

echo "# 3c. /dist/metainfo.json Cache-Control: no-store"
# The Add-Device install command pins OMT_RELEASE_HOST=<origin>/dist, so omtc's
# upgrade path fetches the dist/ copy. The dist/ catch-all would stamp it
# immutable for a year — the device would never see a new train.
H=$(hdr "$BASE/dist/metainfo.json" "Cache-Control")
[[ "$H" == no-store* ]] || fail "/dist/metainfo.json Cache-Control=\"$H\" (expected no-store)"

echo "# 4. ui/ Cache-Control: immutable"
UI=$(curl -sk "$BASE/metainfo.json" | jq -r '.ui.entry.terminal // empty')
if [[ -n "$UI" ]]; then
    H=$(hdr "$BASE/$UI" "Cache-Control")
    [[ "$H" == *immutable* ]] || fail "ui Cache-Control=\"$H\" (expected immutable)"
else
    echo "  note: no ui.entry.terminal in metainfo.json — skipping"
fi

echo "# 5. index.html has CSP header"
H=$(hdr "$BASE/" "Content-Security-Policy")
[[ -n "$H" ]] || fail "index.html missing Content-Security-Policy"
[[ "$H" == *"default-src 'self'"* ]] || fail "CSP missing default-src 'self': $H"

echo "# 6. CORS does NOT honour attacker origin"
H=$(hdr "$BASE/api/v1/version" "Access-Control-Allow-Origin" -H "Origin: https://attacker.example")
if [[ "$H" == "*" ]]; then
    fail "CORS Allow-Origin=* (MUST be origin-bound)"
fi
if [[ "$H" == "https://attacker.example" ]]; then
    fail "CORS echoed attacker origin"
fi

echo "# 7. Defence-in-depth response headers on index.html"
for h in "X-Content-Type-Options" "X-Frame-Options" "Referrer-Policy"; do
    V=$(hdr "$BASE/" "$h")
    [[ -n "$V" ]] || fail "missing header $h on index.html"
done

echo "# 8. CORS preflight advertises PATCH (omtn cross-origin PATCH)"
# The bundled omta inside omtn runs on the tauri origin, so every API call is
# cross-origin. PATCH (e.g. the session pending toggle) triggers a preflight;
# if the allow-methods list omits PATCH the browser blocks the request and the
# page surfaces "Failed to fetch".
PREF=$(curl -sk -X OPTIONS -D - -o /dev/null "$BASE/api/v1/terminal/sessions/x" \
    -H "Origin: https://tauri.localhost" \
    -H "Access-Control-Request-Method: PATCH" \
    -H "Access-Control-Request-Headers: content-type" | tr -d '\r')
ALLOWED=$(printf '%s\n' "$PREF" \
    | awk -F': ' 'tolower($1) == "access-control-allow-methods" {print $2; exit}')
[[ "$ALLOWED" == *PATCH* ]] \
    || fail "CORS allow-methods=\"$ALLOWED\" missing PATCH — cross-origin PATCH fails with Failed to fetch"

echo "nginx_prefix_contract: all checks pass"
