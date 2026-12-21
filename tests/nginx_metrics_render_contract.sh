#!/usr/bin/env bash
# nginx_metrics_render_contract.sh — ensure every rendered nginx topology keeps
# /metrics on the proxied omts path instead of falling through to the SPA.
set -euo pipefail

if REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null)"; then :; else
    REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
fi
cd "$REPO_ROOT"

fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }
pass() { printf 'ok: %s\n' "$1"; }

assert_metrics_proxy() {
    local env_name="$1"
    local rendered
    local url_prefix

    rendered="$(bash deploy/nginx/render.sh "$env_name")"
    # shellcheck disable=SC1091
    eval "$("$REPO_ROOT/scripts/load-env.sh" "$env_name")"
    url_prefix="$OMT_ENV_URL_PREFIX"

    grep -Fq "location = $url_prefix/metrics {" <<<"$rendered" \
        || fail "$env_name render missing exact /metrics location"
    grep -Fq "proxy_pass http://127.0.0.1:" <<<"$rendered" \
        || fail "$env_name render missing loopback proxy_pass for /metrics"
    grep -Fq "/metrics;" <<<"$rendered" \
        || fail "$env_name render missing proxied /metrics upstream"
    pass "$env_name render exposes /metrics via nginx"
}

assert_metrics_proxy prod
assert_metrics_proxy test
