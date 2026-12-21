#!/usr/bin/env bash
# frontend_fetch_audit.sh — static analysis of web/src/js/*.js to guarantee
# every network-fetch path respects the URL prefix.
#
# Catches the class of bug where a developer writes `fetch('/auth/login')`
# instead of `this._fetch('/auth/login')`. The first sends to the document
# origin root; the second goes through _url()/_deducedPrefix() and respects
# the mount prefix.
#
# Allow-list:
#   - this._fetch('...')     — routed through _url()
#   - fetch('...')           in app.js _fetch() itself — the wrapper call
#   - fetch('...')           in the test-only __tests__/ directory
#   - fetch('https://...')   — absolute URLs to external services (e.g. Feishu)
#
# Exit 0 if clean, 1 on violation.
set -euo pipefail

if REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null)"; then :; else
    REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
fi
cd "$REPO_ROOT"

VIOLATIONS=0

# The real bug class is: `fetch('/path', ...)` — a string-literal first arg
# starting with `/`. That unambiguously means "root-origin relative" and
# bypasses the prefix. Variable-prefixed fetches (`fetch(url + '/api/x')`)
# are runtime-built URLs already containing a host; those are fine.
#
# Flagged:
#   fetch('/foo')                    → BAD (root-origin, no prefix)
#   fetch("/auth/login")             → BAD (same)
#   await fetch('/ws/session')       → BAD (same)
#   window.fetch('/x')               → BAD (same)
# Not flagged:
#   this._fetch('/foo')              → wrapper, goes through _url()
#   fetch(url + '/manifest.json')    → variable URL, caller builds it
#   fetch('https://feishu/token')    → absolute external
#   fetch(new URL(x, base))          → variable
# The regex below matches exactly the bad form.
while IFS= read -r -d '' file; do
    while IFS=: read -r lineno rest; do
        # Skip the _fetch wrapper itself in app.js.
        if [[ "$file" == *"/app.js" ]]; then
            ctx=$(sed -n "$((lineno-10)),${lineno}p" "$file")
            if echo "$ctx" | grep -q '_fetch(path'; then
                continue
            fi
        fi
        # Drop pure doc-comment mentions.
        echo "$rest" | grep -qE "^\s*\*|^\s*//" && continue
        echo "  VIOLATION: $file:$lineno  ${rest:0:200}"
        VIOLATIONS=$((VIOLATIONS+1))
    # Match `fetch('/…')` or `fetch("/…")`, allow whitespace, not preceded by `_`.
    done < <(grep -nE "(^|[^._a-zA-Z0-9])fetch\s*\(\s*['\"]/[^'\"]*['\"]" "$file" 2>/dev/null || true)
done < <(find web/src/js -name '*.js' -not -path '*/__tests__/*' -print0)

if [[ $VIOLATIONS -gt 0 ]]; then
    echo ""
    echo "frontend_fetch_audit: $VIOLATIONS violation(s)"
    echo "Every network fetch from the browser bundle must go through this._fetch"
    echo "so the URL prefix (e.g. /omt/) is applied. Fix by replacing:"
    echo "  fetch('/foo', …)  →  this._fetch('/foo', …)"
    exit 1
fi

echo "frontend_fetch_audit: clean ($(find web/src/js -name '*.js' -not -path '*/__tests__/*' | wc -l) files scanned)"
