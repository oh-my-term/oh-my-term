#!/usr/bin/env bash
# WebSocket-through-nginx smoke test.
#
# Requires a LIVE deployment. Run after `/deploy <env>`.
#
# Strategy:
#   - websocat if installed (apt install websocat): full ping/pong exchange.
#   - fallback: curl with Upgrade/Connection headers; assert 101 Switching
#     Protocols in the response status line.
set -euo pipefail

ENV_NAME="${1:-test}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=/dev/null
eval "$("$REPO_ROOT/scripts/load-env.sh" "$ENV_NAME")"

WS_URL="${OMT_ENV_PUBLIC_URL/https:/wss:}"
WS_URL="${WS_URL/http:/ws:}"
# /ws/client validates the device token from Sec-WebSocket-Protocol before accepting the WebSocket upgrade.
# Create a short-lived smoke device via the test-env test-auth path so this probe
# exercises the real omtc-facing route instead of depending on a stale token.
TEST_TOKEN="${E2E_TEST_TOKEN:-${SC_TEST_TOKEN:-}}"
if [[ -z "$TEST_TOKEN" ]]; then
    echo "FAIL: E2E_TEST_TOKEN/SC_TEST_TOKEN missing; cannot mint smoke device token"
    exit 1
fi

# issue #16 B1-04: a write that rides the session cookie must carry an
# Origin the deployment serves, or omts answers 403.
PUBLIC_ORIGIN=$(sed -E 's#^(https?://[^/]+).*#\1#' <<<"$OMT_ENV_PUBLIC_URL")
CURL_BASE=(curl --http1.1 --noproxy '*' -sk -H "Origin: $PUBLIC_ORIGIN")
COOKIE_JAR="$(mktemp)"
DEVICE_ID=""
cleanup() {
    if [[ -n "$DEVICE_ID" ]]; then
        "${CURL_BASE[@]}" -b "$COOKIE_JAR" -X DELETE \
            "$OMT_ENV_PUBLIC_URL/api/v1/admin/devices/$DEVICE_ID" >/dev/null 2>&1 || true
    fi
    rm -f "$COOKIE_JAR"
}
trap cleanup EXIT

AUTH_CODE=$("${CURL_BASE[@]}" -c "$COOKIE_JAR" -o /dev/null -w '%{http_code}' \
    "$OMT_ENV_PUBLIC_URL/auth/test?token=$TEST_TOKEN")
if [[ "$AUTH_CODE" != "302" ]]; then
    echo "FAIL: test auth returned $AUTH_CODE"
    exit 1
fi

REG=$("${CURL_BASE[@]}" -b "$COOKIE_JAR" -X POST \
    "$OMT_ENV_PUBLIC_URL/api/v1/devices/reg-token" \
    -H 'Content-Type: application/json' -d '{}')
REG_TOKEN=$(echo "$REG" | jq -r '.reg_token // empty')
if [[ -z "$REG_TOKEN" ]]; then
    echo "FAIL: could not create registration token: $REG"
    exit 1
fi

REGISTERED=$("${CURL_BASE[@]}" -X POST \
    "$OMT_ENV_PUBLIC_URL/api/v1/devices/register" \
    -H "X-Reg-Token: $REG_TOKEN" \
    -H 'Content-Type: application/json' \
    -d '{"name":"ws-nginx-smoke"}')
DEVICE_ID=$(echo "$REGISTERED" | jq -r '.device_id // empty')
TOKEN=$(echo "$REGISTERED" | jq -r '.device_token // empty')
if [[ -z "$DEVICE_ID" || -z "$TOKEN" ]]; then
    echo "FAIL: could not register smoke device: $REGISTERED"
    exit 1
fi

TARGET="$WS_URL/ws/client?pid=0&version=0.0.0&os=linux&takeover=false"
TOKEN_PROTOCOL="device-token.$TOKEN"

echo "## WS upgrade through nginx → $TARGET"

echo "# curl header probe — read status line"
# Derive HTTPS URL for curl (which does not understand wss:// schemes directly
# for header-only probes unless using --include).
HTTP_URL="${OMT_ENV_PUBLIC_URL}/ws/client?pid=0&version=0.0.0&os=linux&takeover=false"
OUT=$("${CURL_BASE[@]}" -i \
    -H "Connection: Upgrade" \
    -H "Upgrade: websocket" \
    -H "Sec-WebSocket-Protocol: $TOKEN_PROTOCOL" \
    -H "Sec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==" \
    -H "Sec-WebSocket-Version: 13" \
    --max-time 5 \
    "$HTTP_URL" 2>&1 | head -1 || true)

echo "  status line: $OUT"
case "$OUT" in
    *"101"*Switching*)
        echo "ws_through_nginx: 101 Switching Protocols observed"
        exit 0
        ;;
    *)
        echo "FAIL: did not observe 101 Switching Protocols"
        echo "  (nginx must forward Upgrade + Connection headers; see deploy/nginx/*.template)"
        exit 1
        ;;
esac
