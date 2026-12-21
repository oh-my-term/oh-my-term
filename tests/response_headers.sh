#!/usr/bin/env bash
# Focused response-header test: cache policy + CSP + CORS defence-in-depth.
#
# Subset of nginx_prefix_contract.sh — runs cheaper, callable on its own from
# CI or /e2e-test. Requires LIVE deployment.
set -euo pipefail

ENV_NAME="${1:-test}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=/dev/null
eval "$("$REPO_ROOT/scripts/load-env.sh" "$ENV_NAME")"

BASE="$OMT_ENV_PUBLIC_URL"
echo "## response headers against $BASE"
fail() { echo "FAIL: $*" >&2; exit 1; }

hdr() {
    local url="$1"; local key="$2"; shift 2
    # Drain all headers: early awk exit can SIGPIPE curl/tr under pipefail
    # when the CSP header exceeds the pipe buffer. Print only the first match.
    curl -sk -I "$@" "$url" | tr -d '\r' \
        | awk -F': ' -v k="$key" '!seen && tolower($1) == tolower(k) {seen=1; $1=""; sub(/^ /,""); print}'
}

echo "# index.html no-store"
V=$(hdr "$BASE/" "Cache-Control")
[[ "$V" == no-store* ]] || fail "index Cache-Control=\"$V\""

echo "# metainfo.json no-store"
V=$(hdr "$BASE/metainfo.json" "Cache-Control")
[[ "$V" == no-store* ]] || fail "metainfo Cache-Control=\"$V\""

echo "# ui/*.html immutable"
UI=$(curl -sk "$BASE/metainfo.json" | jq -r '.ui.entry.terminal // empty')
if [[ -n "$UI" ]]; then
    # API deployments publish metainfo but do
    # not ship ui/ pages — skip the page-header assertions there instead of
    # reporting a false FAIL (the landing at / is the index assertion above).
    CODE=$(curl -sk -o /dev/null -w '%{http_code}' "$BASE/$UI")
    if [[ "$CODE" != "200" ]]; then
        echo "# ui pages not deployed ($UI -> $CODE) — skipped"
        UI=""
    fi
fi
if [[ -n "$UI" ]]; then
    V=$(hdr "$BASE/$UI" "Cache-Control")
    [[ "$V" == *immutable* ]] || fail "ui Cache-Control=\"$V\""
    V=$(hdr "$BASE/$UI" "Content-Security-Policy")
    [[ -n "$V" ]] || fail "CSP missing on $UI"
    [[ "$V" != *"https://cdn.jsdelivr.net"* ]] || fail "ui CSP still allows unused jsDelivr origin: $V"
    [[ "$V" == *"frame-ancestors 'none'"* ]] || fail "ui CSP missing frame-ancestors 'none': $V"
    V=$(hdr "$BASE/$UI" "X-Frame-Options")
    [[ "${V,,}" == *deny* ]] || fail "ui X-Frame-Options=\"$V\""
fi

echo "# CSP header"
V=$(hdr "$BASE/" "Content-Security-Policy")
[[ -n "$V" ]] || fail "CSP missing on index.html"
[[ "$V" == *"default-src 'self'"* ]] || fail "CSP missing default-src: $V"
[[ "$V" == *"frame-ancestors 'none'"* ]] || fail "CSP missing frame-ancestors 'none': $V"

echo "# X-Content-Type-Options / X-Frame-Options / Referrer-Policy"
for h in "X-Content-Type-Options:nosniff" "X-Frame-Options:DENY" "Referrer-Policy:same-origin"; do
    key="${h%%:*}"
    want="${h#*:}"
    V=$(hdr "$BASE/" "$key")
    [[ -n "$V" ]] || fail "$key missing"
    # Loose match: case-insensitive contains.
    [[ "${V,,}" == *"${want,,}"* ]] || fail "$key = \"$V\" (expected contains \"$want\")"
done

# HSTS is prod-only (issue #184 P4): the prod drop-in adds it wherever a real
# TLS cert terminates. The self-signed test env deliberately skips it, so gate
# on the env role from load-env.sh.
echo "# HSTS (production only)"
if [[ "${OMT_ENV_ROLE:-}" == "production" ]]; then
    V=$(hdr "$BASE/" "Strict-Transport-Security")
    [[ "$V" == "max-age=31536000"* ]] || fail "index HSTS=\"$V\" (expected max-age=31536000, no includeSubDomains)"
    [[ "$V" != *includeSubDomains* ]] || fail "index HSTS must not force includeSubDomains: $V"
fi

echo "# CORS does NOT allow attacker origin"
V=$(hdr "$BASE/api/v1/version" "Access-Control-Allow-Origin" -H "Origin: https://attacker.example")
[[ "$V" != "*" ]] || fail "CORS allows wildcard origin"
[[ "$V" != "https://attacker.example" ]] || fail "CORS echoed attacker origin"

# Tauri WebView origins MUST be allowlisted on /auth/ and /api/.
# Without these, the omtn-android + desktop Tauri WebView gets CORS-blocked
# trying to POST /auth/login from origin "http://omt-web.localhost"
# (Android Tauri custom-scheme synthesis) or "tauri.localhost" (desktop).
# This is the regression we hit after dropping the http_proxy bridge —
# pin the fix here so a future render+deploy that strips the allowlist
# trips this test instead of breaking production sign-in silently.
echo "# CORS allowlist: Tauri WebView origins on /auth/"
for origin in "http://omt-web.localhost" "http://tauri.localhost" "https://tauri.localhost" "tauri://localhost"; do
    V=$(hdr "$BASE/auth/providers" "Access-Control-Allow-Origin" -H "Origin: $origin")
    [[ "$V" == "$origin" ]] || fail "auth/providers did not echo allowed origin '$origin' (got '$V')"
done

# Static download-modal paths (metainfo.json + dist/<binary>) MUST carry the
# same CORS allowlist as /auth/ and /api/. The omtn-win/mac shells (origin
# https://tauri.localhost, omta-loader bundle) cross-origin GET metainfo.json
# and HEAD-probe dist/<binary> from web/src/js/downloads.js; without
# per-location CORS the browser blocks with "Failed to fetch" and the modal
# shows "Failed to load downloads".
echo "# CORS allowlist: metainfo.json (desktop download modal)"
V=$(hdr "$BASE/metainfo.json" "Access-Control-Allow-Origin" -H "Origin: https://tauri.localhost")
[[ "$V" == "https://tauri.localhost" ]] \
    || fail "metainfo.json did not echo allowed origin (got '$V')"
# Cache-Control must remain no-store after the location split.
V=$(hdr "$BASE/metainfo.json" "Cache-Control")
[[ "$V" == no-store* ]] || fail "metainfo.json Cache-Control regressed to '$V'"

echo "# CORS allowlist: dist binary (desktop download modal HEAD probe)"
# Binary names are versioned (omtn-desktop-*-vX.Y.Z.zip) — discover one from
# metainfo.json instead of hardcoding. Filter to a downloadable artifact (not
# a *.manifest.json key) so we exercise the dist/ catch-all location.
DIST_BIN=$(curl -sk "$BASE/metainfo.json" \
    | jq -r '.binaries | keys[] | select(test("\\.(zip|apk|exe|dmg|AppImage|deb|rpm|gz)$"))' \
    | head -1)
DIST_BIN=${DIST_BIN:-$(curl -sk "$BASE/metainfo.json" | jq -r '.binaries | keys[]' | head -1)}
if [[ -n "$DIST_BIN" ]]; then
    DIST_URL="$BASE/dist/$(jq -rn --arg k "$DIST_BIN" '$k|@uri')"
    V=$(hdr "$DIST_URL" "Access-Control-Allow-Origin" -H "Origin: https://tauri.localhost")
    [[ "$V" == "https://tauri.localhost" ]] \
        || fail "dist binary '$DIST_BIN' did not echo allowed origin (got '$V')"
    # Cache-Control must stay immutable on the catch-all dist path.
    V=$(hdr "$DIST_URL" "Cache-Control")
    [[ "$V" == *immutable* ]] || fail "dist Cache-Control regressed to '$V'"
    # Defence-in-depth: an attacker origin must NOT be echoed (no wildcard).
    V=$(hdr "$DIST_URL" "Access-Control-Allow-Origin" -H "Origin: https://attacker.example")
    [[ "$V" != "*" && "$V" != "https://attacker.example" ]] \
        || fail "dist echoed attacker origin '$V'"
else
    echo "# (no binaries in metainfo.json — skipping dist HEAD-probe)"
fi

echo "# CORS preflight: OPTIONS /auth/login from omt-web.localhost"
PRE=$(curl -sk -o /dev/null -w '%{http_code}' -X OPTIONS \
    -H "Origin: http://omt-web.localhost" \
    -H "Access-Control-Request-Method: POST" \
    -H "Access-Control-Request-Headers: Content-Type" \
    "$BASE/auth/login")
[[ "$PRE" == "204" ]] || fail "OPTIONS preflight on /auth/login got $PRE (expected 204)"

V=$(hdr "$BASE/auth/login" "Access-Control-Allow-Origin" -X OPTIONS \
    -H "Origin: http://omt-web.localhost" \
    -H "Access-Control-Request-Method: POST")
[[ "$V" == "http://omt-web.localhost" ]] || fail "preflight ACAO=\"$V\" (expected http://omt-web.localhost)"

V=$(hdr "$BASE/auth/login" "Access-Control-Allow-Methods" -X OPTIONS \
    -H "Origin: http://omt-web.localhost" \
    -H "Access-Control-Request-Method: POST")
[[ "${V,,}" == *post* ]] || fail "preflight ACAM=\"$V\" (must include POST)"

V=$(hdr "$BASE/auth/login" "Access-Control-Allow-Headers" -X OPTIONS \
    -H "Origin: http://omt-web.localhost" \
    -H "Access-Control-Request-Method: POST" \
    -H "Access-Control-Request-Headers: Content-Type")
[[ "${V,,}" == *content-type* ]] || fail "preflight ACAH=\"$V\" (must include Content-Type)"

echo "response_headers: all checks pass"
