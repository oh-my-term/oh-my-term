#!/usr/bin/env bash
# frontend_link_audit.sh — grep every absolute-path URL construction in the
# web bundle and fail on any that bypasses the prefix helpers.
#
# Motivation: after the /omt-prod prefix refactor, several bugs shipped in
# quick succession — each one a new flavor of "someone constructed a URL
# like '/foo' without going through the prefix wrapper":
#
#   - fetch('/auth/login')                — fetch-path audit caught this
#   - window.location.href = '/terminal'  — fixed manually
#   - fetch('/api/v1/version') for badges — fixed manually
#   - curl ${origin}/i/v3/sh + UI '/settings/oauth/link/...' href
#   - <a href="/"> back-to-dashboard on admin + trusted-devices pages
#   - onclick="window.location.href='/admin'"
#
# One audit script per category doesn't scale. This sweeps ALL categories
# at once. Exit 0 clean, 1 on violation.
set -euo pipefail

if REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null)"; then :; else
    REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
fi
cd "$REPO_ROOT"

VIOLATIONS=0

# Allow-list lines that legitimately use root-absolute URLs.
# Patterns matched here are skipped. Add with care — each entry is a
# promise "this line's URL does not need prefix wrapping".
is_allowed() {
    local rest="$1"
    # Allow-listed patterns — return 0 if any match.
    case "$rest" in
        # External absolute URLs (not omts-prefix-relevant)
        *'href="http'*|*'src="http'*|*'href="data:'*) return 0 ;;
        # Wrapped fetch/url: runs through _deducedPrefix
        *'_fetch('*|*'_url('*|*'_wsUrl('*) return 0 ;;
        # Inline prefix helpers used correctly
        *'OMT_PREFIX'*|*'_deducedPrefix'*|*'omtPath('*) return 0 ;;
        # Lines that build URLs by concatenation — runtime, not literal
        *'+\`'*|*"+\'"*|*'+"'*) return 0 ;;
        # data-* custom attributes
        *'data-action='*|*'data-'*'="/'*) return 0 ;;
    esac
    # Doc comment / inline comment line?
    case "$rest" in
        *' * '*|'//'*|*'  //'*) return 0 ;;
    esac
    return 1
}

check_line() {
    local file="$1" lineno="$2" rest="$3"
    if is_allowed "$rest"; then
        return 0
    fi
    echo "  VIOLATION: $file:$lineno  ${rest:0:200}"
    VIOLATIONS=$((VIOLATIONS+1))
}

scan_file() {
    local file="$1"
    # Patterns that indicate a bare root-absolute URL/link:
    #   href="/...", href='/...', href=`/...`
    #   location.href = "/...", location.assign/replace/pathname = "/..."
    #   window.location = '/...'
    #   window.open('/...')
    #   fetch('/...')                           (fetch_audit catches too)
    #   new WebSocket('/...')
    # We positively match any of these with a '/' literal path, then the
    # allowlist filters out the legit ones (wrapped fetch, external URL, etc.).
    while IFS=: read -r lineno rest; do
        check_line "$file" "$lineno" "$rest"
    done < <(grep -nE \
        "(href|action|src)[[:space:]]*=[[:space:]]*['\"\`]/[a-z]|(location\.(href|pathname|assign|replace)|window\.location)[[:space:]]*=[[:space:]]*['\"\`]/[a-z]|window\.open[[:space:]]*\([[:space:]]*['\"\`]/|new WebSocket[[:space:]]*\([[:space:]]*['\"\`]/|fetch[[:space:]]*\([[:space:]]*['\"\`]/[a-z]" \
        "$file" 2>/dev/null || true)
}

while IFS= read -r -d '' f; do
    scan_file "$f"
done < <(find web/src -type f \( -name '*.js' -o -name '*.html' \) -not -path '*/__tests__/*' -print0)

if [[ $VIOLATIONS -gt 0 ]]; then
    echo ""
    echo "frontend_link_audit: $VIOLATIONS violation(s)"
    echo ""
    echo "Any URL that goes to the omts server must respect the mount prefix."
    echo "Fixes by category:"
    echo "  fetch('/x')                → this._fetch('/x')"
    echo "  href='/x'                  → use _deducedPrefix() at render time"
    echo "  location.href='/x'         → location.href = app._deducedPrefix() + '/x'"
    echo "  window.open('/x')          → same"
    echo "  new WebSocket('/x')        → use this._wsUrl('/x')"
    echo "  standalone admin.html/etc  → use omtPath('/x') helper at top of file"
    exit 1
fi

echo "frontend_link_audit: clean"
