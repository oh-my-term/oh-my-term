#!/usr/bin/env bash
# nginx_route_proxy_coverage.sh — exhaustive contract test that every path
# under <prefix> handled by omts is actually proxied by nginx (not caught by
# the SPA fallback).
#
# Bug class this catches: the Link Feishu bug.
#   - User clicks <a href="/omt-prod/settings/oauth/link/feishu">
#   - Browser hits nginx with GET /omt-prod/settings/oauth/link/feishu
#   - nginx has no `location /omt-prod/settings/` proxy rule
#   - try_files fallback serves `/omt-prod/index.html`
#   - Browser sees SPA shell instead of the IdP redirect
#
# The smoke says "200 OK so it's fine" — WRONG, 200 OK returning SPA HTML is
# the bug. This test asserts response characteristics instead of status code:
#
#   • If path is an API → content-type is application/json or equivalent.
#   • If path is a redirect → status 302/303/301 + Location header.
#   • Index-fallback pages (the SPA catch-all) have SPA markers in body;
#     any proxied path MUST NOT match those markers.
#
# Usage: bash tests/nginx_route_proxy_coverage.sh <env-name>
set -euo pipefail

ENV_NAME="${1:-prod}"
if REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null)"; then :; else
    REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
fi
# shellcheck disable=SC1091
eval "$("$REPO_ROOT/scripts/load-env.sh" "$ENV_NAME")"
BASE="$OMT_ENV_PUBLIC_URL"
# issue #16 B1-05: omts names the session cookie `__Host-jwt_token` behind https.
COOKIE_NAME="jwt_token"
[[ "$BASE" == https://* ]] && COOKIE_NAME="__Host-jwt_token"

pass() { printf '  \033[32m✓\033[0m %s\n' "$1"; }
fail() { printf '  \033[31m✗ FAIL:\033[0m %s\n' "$1" >&2; exit 1; }

echo "# nginx route-proxy coverage against $BASE"

# Marker of the SPA index.html fallback (change if index.html template changes)
SPA_MARKER='Oh My Term</title>'

# Helper: fetch headers + first 500 bytes of body, print "code content-type first-line"
probe() {
    local path="$1" cookie="$2"
    local out
    out=$(curl -sk -i --max-time 5 ${cookie:+-H "Cookie: $COOKIE_NAME=$cookie"} "$BASE$path")
    echo "$out"
}

# Build a logged-in cookie via the /auth/login path. We need a live admin pw.
# Read from the caller ($OMT_ADMIN_PASSWORD env) — if absent, skip auth-gated
# assertions and report.
COOKIE=""
if [[ -n "${OMT_ADMIN_PASSWORD:-}" ]]; then
    LOGIN=$(curl -sk -i -X POST "$BASE/auth/login" \
        -H 'Content-Type: application/json' \
        -d "{\"username\":\"${OMT_ADMIN_USERNAME:-admin}\",\"password\":\"$OMT_ADMIN_PASSWORD\"}")
    COOKIE=$(echo "$LOGIN" | grep -i '^set-cookie:.*jwt_token=' | head -1 \
            | sed -E 's/^[^:]+:[[:space:]]*(__Host-)?jwt_token=([^;]+);.*/\2/' | tr -d '\r')
    if [[ -z "$COOKIE" ]]; then
        echo "(warning) login failed, auth-gated probes will be skipped" >&2
    fi
fi

# ─────────────────────────────────────────────────────────────────────
# Category 1: API routes — must return JSON (NOT index.html fallback).
# ─────────────────────────────────────────────────────────────────────
for path in /api/v1/version /api/v1/user/profile /api/v1/devices; do
    body=$(curl -sk --max-time 5 ${COOKIE:+-H "Cookie: $COOKIE_NAME=$COOKIE"} "$BASE$path")
    if grep -q "$SPA_MARKER" <<<"$body"; then
        fail "$path returned SPA HTML fallback — nginx proxy_pass missing for /api/"
    fi
    ctype=$(curl -sk --max-time 5 -I ${COOKIE:+-H "Cookie: $COOKIE_NAME=$COOKIE"} "$BASE$path" \
            | grep -i '^content-type:' | tr -d '\r')
    case "$ctype" in
        *application/json*|*text/plain*) ;;
        *) fail "$path returned non-JSON content-type: $ctype" ;;
    esac
done
pass "API routes proxy correctly (JSON content-type, no SPA fallback)"

# ─────────────────────────────────────────────────────────────────────
# Category 2: JSON auth stays proxied; legacy browser-visible OAuth routes
# are blocked so a compromised omts cannot supply a phishing redirect/page.
# ─────────────────────────────────────────────────────────────────────
for path in /auth/status; do
    body=$(curl -sk --max-time 5 "$BASE$path")
    if grep -q "$SPA_MARKER" <<<"$body"; then
        fail "$path returned SPA HTML fallback — nginx proxy_pass missing for /auth/ or /login"
    fi
done
for path in /login /login/oauth/nonexistent /auth/oauth/callback/nonexistent /settings/oauth/link/nonexistent; do
    status=$(curl -sk --max-time 5 -o /dev/null -w '%{http_code}' "$BASE$path")
    [[ "$status" == "404" ]] || fail "$path returned $status (expected nginx 404)"
done
pass "JSON auth is proxied and legacy OAuth navigation is blocked"

# ─────────────────────────────────────────────────────────────────────
# Category 3: trusted static OAuth callback route.
# ─────────────────────────────────────────────────────────────────────
body=$(curl -sk --max-time 5 "$BASE/oauth-callback/contract-test")
grep -q 'Completing sign-in' <<<"$body" \
    || fail "/oauth-callback/<provider> did not serve trusted callback HTML"
body=$(curl -sk --max-time 5 "$BASE/oauth-callback/browser/contract-test")
grep -q 'Completing sign-in' <<<"$body" \
    || fail "legacy /oauth-callback/browser/<provider> did not serve trusted callback HTML"
pass "trusted static OAuth callback route is reachable"

# ─────────────────────────────────────────────────────────────────────
# Category 4: WebSocket upgrade route — nginx must forward Upgrade hdrs.
# We only check that the endpoint does NOT return SPA HTML on GET.
# Full WS upgrade covered by tests/ws_through_nginx.sh.
# ─────────────────────────────────────────────────────────────────────
body=$(curl -sk --max-time 5 "$BASE/ws/client")
if grep -q "$SPA_MARKER" <<<"$body"; then
    fail "/ws/client returned SPA HTML — nginx missing /ws/ proxy"
fi
pass "/ws/* proxy correctly"

# ─────────────────────────────────────────────────────────────────────
# Category 5: Metrics remain proxied on every nginx topology. Depending on
# where this smoke runs from, the caller may or may not be inside the
# configured omts CIDR allowlist. Both outcomes are valid:
#   - 403 JSON for non-allowlisted callers
#   - 200 Prometheus text for allowlisted callers
# Anything else means nginx or omts is wired incorrectly.
# ─────────────────────────────────────────────────────────────────────
body=$(curl -sk --max-time 5 "$BASE/metrics")
if grep -q "$SPA_MARKER" <<<"$body"; then
    fail "/metrics returned SPA HTML fallback — nginx /metrics proxy missing"
fi
status=$(curl -sk --max-time 5 -o /dev/null -w '%{http_code}' "$BASE/metrics")
ctype=$(curl -sk --max-time 5 -I "$BASE/metrics" | grep -i '^content-type:' | tr -d '\r')
case "$status" in
    403)
        case "$ctype" in
            *application/json*) ;;
            *) fail "/metrics 403 returned unexpected content-type: $ctype" ;;
        esac
        pass "/metrics proxy rejects non-allowlisted callers"
        ;;
    200)
        case "$ctype" in
            *text/plain*) ;;
            *) fail "/metrics 200 returned unexpected content-type: $ctype" ;;
        esac
        pass "/metrics proxy allows allowlisted callers and returns Prometheus text"
        ;;
    *)
        fail "/metrics returned unexpected status: $status"
        ;;
esac

# ─────────────────────────────────────────────────────────────────────
# Category 6: SPA fallback is alive AT the prefix root.
# ─────────────────────────────────────────────────────────────────────
body=$(curl -sk --max-time 5 "$BASE/")
if ! grep -q "$SPA_MARKER" <<<"$body"; then
    fail "$BASE/ did NOT return SPA — index.html fallback is broken"
fi
pass "SPA fallback at prefix root works"

# ─────────────────────────────────────────────────────────────────────
# Category 7: bare domain root (no prefix) — MUST NOT leak omts / SPA.
# ─────────────────────────────────────────────────────────────────────
BARE=$(python3 -c "
import sys
from urllib.parse import urlparse
u = urlparse(sys.argv[1])
print(f'{u.scheme}://{u.hostname}' + (f':{u.port}' if u.port else ''))
" "$BASE")
# Bare root MAY be a different site (example.com). Just assert our SPA
# marker does not appear there — otherwise the prefix is leaking.
body=$(curl -sk --max-time 5 "$BARE/")
if grep -q "$SPA_MARKER" <<<"$body"; then
    fail "Bare root $BARE/ returned omts SPA — prefix scoping leaked"
fi
pass "prefix scoping holds — SPA not served at bare root"

# ─────────────────────────────────────────────────────────────────────
# Category 8: dotfiles under the static tree are not served (issue #16
# B3-09) — debug pages and deploy receipts left in the web root must not
# be downloadable. The probed paths do not exist, so on its own this tells a
# stale dotfile apart only where the file would have been served (checked
# against a real nginx before the deny): the root probe answered 200
# index.html in the shapes with an SPA fallback (test, test-multi-node,
# prod-dedicated) and was 404 already in the drop-in shapes; the dist probe
# was 404 already where the template serves dist/ itself and 302 (the
# redirect to the release channel) where the redirect block is installed.
# The rule itself — with the files in the tree — is pinned by release repo
# scripts/test_nginx_templates_live.sh.
# ─────────────────────────────────────────────────────────────────────
for path in /.contract-dotfile-probe /dist/.contract-dotfile-probe; do
    out=$(curl -sk --max-time 5 -w '\n%{http_code}' "$BASE$path")
    status=${out##*$'\n'}
    [[ "$status" == "404" ]] || fail "$path returned $status (dotfiles under the static tree must be 404)"
    if grep -q "$SPA_MARKER" <<<"${out%$'\n'*}"; then
        fail "$path fell through to the SPA — nginx dotfile deny missing"
    fi
done
pass "dotfiles under the static tree are not served"

# ─────────────────────────────────────────────────────────────────────
# Category 9: the app-bundle pages are not served from this origin (issue
# #16 B3-05): native-confirm.html and onboarding.html are omtn windows
# loaded from the app bundle; the deploy payload never ships them, so a
# copy in the web root is a leftover (it used to download with no security
# headers at all). The edge answers 404 whether or not the file is there.
# ─────────────────────────────────────────────────────────────────────
for page in native-confirm.html onboarding.html; do
    status=$(curl -sk --max-time 5 -o /dev/null -w '%{http_code}' "$BASE/$page")
    [[ "$status" == "404" ]] || fail "/$page returned $status (an app-bundle page must not be served from this origin)"
done
pass "app-bundle pages (native-confirm, onboarding) are not served"

echo ""
echo "nginx_route_proxy_coverage: all categories pass"
